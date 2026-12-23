# libretouch-ctrl architecture

`libretouch-ctrl` is the device-policy daemon for libretouch. It turns local
input, remote API requests, playback events, and timers into coherent device
behaviour. It does not play audio, decode media, implement Bluetooth audio, or
write firmware partitions itself.

This document defines the architecture. The repository now contains the five
MVP stages described in `MVP-DESIGN.md`; later subsystems remain planned work.

## System boundary

The daemon is one Rust process with several in-process adapters. Keeping policy
in one process is deliberate: active/standby, the display, buttons, pairing,
and updates interact heavily, while the target is a modest embedded system.
Components that own a security boundary or an independently restartable
service remain separate processes.

```text
 Linux input     HTTPS clients       timers       network/update helpers
      |               |                |                    |
      +---------------+----------------+--------------------+
                              events
                                |
                     +-----------------------+
                     | libretouch-ctrl       |
                     |                       |
                     | coordinator/reducer   |
                     | + immutable snapshot  |
                     +-----------------------+
                         |       |       |
                    commands   render   persisted state
                         |       |       |
                 Batahola D-Bus  |    /var/lib/libretouch-ctrl
                                 |
                              DRM/KMS
```

### Ownership

| Concern | Owner | libretouch-ctrl's role |
|---|---|---|
| Playback, source arbitration, volume, metadata, and the audio graph | Batahola | A control plugin using `org.batahola.Control1` |
| Audio samples and codec mute sequencing | PipeWire and ALSA/ASoC | Never handles PCM or bypasses the sound driver |
| Amplifier standby and fault lines | libretouch-ctrl | Drives and monitors named GPIO lines as part of operating-mode transitions |
| Buttons and IR decoding | Linux input subsystem | Reads `evdev` events and assigns user meaning |
| Device operating mode and idle policy | libretouch-ctrl | Sole authority |
| On-device UI and display ownership | libretouch-ctrl | Renders the current scene through DRM/KMS |
| Wi-Fi authentication | `wpa_supplicant` | Starts bounded provisioning operations and observes results |
| Address configuration | `systemd-networkd` | Observes connectivity; does not become a network manager |
| Bluetooth audio and connected devices | Batahola Bluetooth plugin and BlueZ | Observes the source through Batahola |
| Bluetooth pairing window, confirmation, and LED | `libretouch-ctrl` BlueZ agent | Opens on physical long press or on request over `org.libretouch.Control1`, shows the passkey, authorizes the peer, and drives indication |
| Firmware partition writes and slot validation | Dedicated updater/installer | Checks policy, reports progress, and invokes the updater over local IPC |
| Remote-control authentication and API | libretouch-http | Serves `org.libretouch.Control1` and confirms enrollments at the device |

Only libretouch-ctrl decides whether the appliance is active or in standby.
Batahola's `Suspend`/`Resume` methods release and restore the audio path, but
they do not own the appliance state.

## Rust structure

The project is a small Cargo workspace with two crates and one deployed binary:

```text
crates/
  libretouch-ctrl-core/     pure domain state, events, commands, reducer
  libretouch-ctrl-daemon/   adapters, coordinator, configuration, binary
packaging/
  systemd/
  dbus/
  sysusers/
```

`libretouch-ctrl-core` performs no I/O and has no Tokio dependency. Given a
state and an event, it returns a new state plus effects to execute. This makes
power and input semantics exhaustively testable without D-Bus, a display, or
hardware.

The daemon follows Batahola's Rust baseline: edition 2024, no project-owned
`unsafe`, pedantic Clippy, thin LTO, `panic = "abort"`, and structured tracing.
It uses Tokio and zbus. Batahola is reached only over D-Bus: the daemon
declares its own client side of `org.batahola.Control1` and decodes the
status and activation codes and the metadata keys itself
(`batahola_bus.rs`), with tests pinning them to Batahola's protocol, so the
repository builds without any Batahola crate. Axum with rustls serves the
network API. Hardware and service adapters
sit behind narrow async traits so tests can replace each one independently.

A single-thread Tokio runtime is the default for the AM335x. Blocking device
operations must be short or isolated in a bounded blocking task; no adapter is
allowed to stall the coordinator.

## Event and effect model

All sources of intent produce a typed `Event` on one bounded MPSC channel:

- Linux input events, including press, release, repeat, and recognized chords;
- Batahola property changes and signals;
- authenticated API commands;
- idle and provisioning timer expirations;
- display, network, Bluetooth, and updater results;
- startup discovery and service loss/reconnection.

One coordinator consumes these events in order. The pure reducer validates the
event against the current state and returns zero or more typed `Effect`s, such
as `Batahola::Pause`, `Batahola::Suspend`, `Display::Show(scene)`, or
`Wifi::StartWps`. Effect tasks report completion or failure as new events.
Every long-running effect has an operation id, deadline, and cancellation
rule, so a stale WPS or update result cannot overwrite newer state.

The coordinator publishes a read-only state snapshot through a Tokio `watch`
channel. The display and API serialize this snapshot; they do not reconstruct
state independently from D-Bus signals. API mutations enter the same event
channel as physical buttons, so all control paths have identical semantics.
Backpressure is explicit: transport button repeats may be coalesced, but power,
update, authentication, and error events may never be silently dropped.

No mutex is held across an external `.await`.

## State model

The state is several orthogonal machines, not one large enum.

### Operating mode

`Active -> EnteringStandby -> Standby -> LeavingStandby -> Active`

- Entering standby pauses playback only when it is playing, records that the
  pause was caused by standby, calls Batahola `Suspend`, relinquishes or blanks
  the display, and then permits platform-specific low-power handling.
- Leaving standby due to the power button calls Batahola `Resume` only when
  standby suspended a resumable source.
- A Batahola `SourceActivated` signal with `PluginInitiated` wakes the hardware
  but does not call `Play` or `Resume`: the source is already starting. This
  relies on Batahola atomically leaving its suspended state when it grants that
  activation.
- Explicit source selection while Batahola is suspended already reacquires its
  audio path; libretouch-ctrl wakes the rest of the device in response to the
  activation signal.
- The idle timer runs only while no source is playing or buffering and no
  foreground operation inhibits standby. Activity resets the deadline; it is
  not represented by a chain of independent sleep tasks.
- Failures enter a safe, diagnosable state. Failure to suspend audio leaves the
  appliance active; it must not claim standby while the sink is still held.

The first implementation may stop at audio/display standby. Kernel suspend is
a later platform effect and is enabled per device only after wake sources have
been verified on hardware.

### Playback mirror

Playback status, active source, volume, mute, metadata, and position are a
cache of Batahola `Control1`, not competing authoritative state. On D-Bus
reconnection the adapter obtains a complete snapshot before accepting deltas.
Position is interpolated from the most recent position signal and monotonic
timestamp while playing.

### Foreground interaction

Normal playback UI, settings, Wi-Fi provisioning, Bluetooth pairing, and
firmware update are foreground sessions. At most one owns the display and
special key handling. Each session declares whether it inhibits standby and
what cancels it. Playback state remains independent, so opening settings does
not invent a new playback or power state.

### Connectivity and update state

Wi-Fi, Bluetooth, and firmware updates each have their own bounded state
machine. They expose progress to the shared snapshot but cannot directly
change operating mode; they emit a request that the coordinator may accept.
An installation inhibits standby and ordinary shutdown once the privileged
updater reports that a destructive phase has begun.

## Batahola integration

libretouch-ctrl is a control-only Batahola plugin and a client of
`org.batahola.Control1`. It runs as its own systemd service because its device
permissions, persistent state, and lifecycle differ from source plugins. It
does not export `org.batahola.Source1` and has no PipeWire node.

The current Batahola protocol already provides the core paths needed here:

- play, pause, stop, next, previous, volume, and mute;
- source listing and explicit source activation;
- `ActivateSourceItem` for presets;
- metadata and playback property notifications;
- `Suspend` and `Resume` for releasing the audio path;
- `SourceActivated(source, cause)` to distinguish user selection from a
  plugin-initiated wake;
- browse and search for selecting preset content.

Several documented Batahola additions are dependencies for later features:

1. a control-only SDK registration path, so the plugin can register for
   diagnostics without pretending to be a source;
2. generic source actions for thumbs up/down;
3. opaque plugin events for connection notices and errors;
4. a driven position signal for progress display.

There is also one current standby correctness gap: plugin-initiated activation
is granted while suspended, but Batahola does not yet clear its `Suspended`
flag. That transition must atomically discard the old resume target, clear
`Suspended`, and activate the requesting source before automatic wake can be
implemented. Calling `Resume` from libretouch-ctrl is not a valid workaround:
it can restore the old source over the newly activated one and changes the
activation cause to `UserSelected`.

Until control-only registration exists, the daemon can operate as an
unregistered `Control1` client in the `batahola-control` group. Registration is
diagnostic, not a prerequisite for receiving broadcast state changes. The
Bluetooth plugin does not register a BlueZ agent. Pairing confirmation is an
appliance-policy and display concern, so libretouch-ctrl is the one agent; the
plugin remains a watcher of connected audio devices.

The bundled Batahola HTTP-control plugin is not enabled on a libretouch image;
libretouch-ctrl is the appliance API and having two network control planes
would produce inconsistent authorization and device policy.

## Input handling

Input devices are discovered by stable udev properties and capabilities, not
by `/dev/input/eventN`. Kernel key codes are normalized into domain actions.
The mapping is configurable per supported device, with the device-tree mapping
as the default.

Chord, long-press, and repeat recognition lives in one input interpreter:

- a chord suppresses its component short presses once recognized;
- power and preset long-press are edge-triggered and never repeat;
- volume may repeat with a bounded rate;
- IR and keypad input produce the same domain action and therefore the same
  result;
- unsupported keys are logged at debug level and otherwise ignored.

## Display

The display adapter is the sole long-lived DRM/KMS owner. The boot-splash
service must stop and release the DRM device before libretouch-ctrl starts
rendering. Rendering consumes immutable view models derived from the shared
snapshot; views never call Batahola or mutate policy directly.

Display support is capability-based. A headless device uses a no-op adapter,
and UI flows that require user-visible data choose an alternative: Bluetooth
uses confirmation without a PIN where supported, and Wi-Fi provisioning uses
PBC unless a secure PIN can actually be presented.

## Amplifier control

The amplifier adapter requests the named `amp_enable` line, and optionally
monitors `ampfault`, through the kernel GPIO character-device ABI v2 and safe
Rust bindings. It must never use the deprecated
`/sys/class/gpio` interface or identify a line by a global GPIO number. Line
polarity is device configuration. libretouch-ctrl only places the amplifier in
or out of standby as part of the operating-mode transition; all audio-path
sequencing remains entirely the responsibility of the audio driver.

## Wi-Fi and Bluetooth

The Wi-Fi adapter uses `wpa_supplicant`'s control API for scan, association,
and WPS. `systemd-networkd` remains responsible for addresses and routes. AP
provisioning is performed by a small root-owned network helper over a private
Unix socket because changing interface mode, addresses, DHCP service, and
firewall state is privileged. Its protocol exposes complete operations such
as `StartProvisioningAp` and `StopProvisioningAp`, not arbitrary commands or
file writes.

Provisioning credentials must be unique per device or freshly generated for a
session. A shared hard-coded AP password is not an acceptable secret. All
provisioning modes time out and restore the previous client configuration
after failure or cancellation.

libretouch-ctrl registers one `DisplayYesNo` agent directly with BlueZ. It
shows the six-digit passkey through the normal serialized display state,
authorizes the paired peer, and marks it trusted when BlueZ requests the
first service connection. Registration retries across controller and
bluetoothd startup races. The adapter is otherwise neither discoverable nor
pairable: a long press of the physical Aux/Bluetooth key or an authenticated
`POST /api/v1/bluetooth/pairing` request opens both properties for exactly 60
seconds on display and headless products. Bluetooth-function
LEDs blink during the window, remain solid while any device is connected, and
are off otherwise. The Batahola Bluetooth plugin registers no agent;
it keeps transport knowledge by watching connected devices and mapping their
PipeWire nodes into sources.

## Presets and settings

A preset contains a Batahola source id, an opaque item id returned by that
source, and cached presentation metadata. Selection calls
`ActivateSourceItem`; libretouch-ctrl never parses the item id. If the source
is absent, the assignment is retained and reported as unavailable rather than
deleted.

Factory/deployment configuration is strict TOML under
`/etc/libretouch-ctrl/`. Mutable owner settings, presets, API clients, and the
device TLS identity live under `/var/lib/libretouch-ctrl/`; transient state
lives under `/run/libretouch-ctrl/`. Persistent documents are versioned and
written with temporary-file, `fsync`, atomic-rename, and directory-`fsync`
semantics. Runtime playback state and timers are never persisted.

The final writable location is a platform integration requirement: the NAND
image must provide durable writable storage before settings or credentials can
be claimed to survive an update or power loss.

## Network API and security

The public interface is versioned HTTPS JSON under `/api/v1`. The MVP uses
bounded polling of complete state snapshots. A later WebSocket event stream
may carry state revisions once a real client requires it; such clients first
fetch a complete snapshot, apply ordered revisions, and refetch if they miss
one. Mutation responses identify the accepted state revision, and naturally
repeatable operations are idempotent.

TLS uses a per-device key generated on first boot. A self-signed certificate
provides device identity only when a client pins it, so pairing transfers and
pins that identity. Authentication is required by default using independently
revocable client credentials. An explicit trusted-LAN mode may disable request
authentication, but never TLS. Provisioning and client enrollment are
available only during a short window opened by physical input; possession of
network access alone cannot enroll an administrator.

The server has request-size, connection-count, and rate limits suitable for
the target. Secrets are never logged, and API errors expose stable codes while
detailed causes stay in the journal.

## Proposal: network interfaces as separate adapters

*Status: libretouch-http is implemented (`docs/http-api.md`); libretouch-mqtt
is planned.*

Today the HTTPS API lives inside libretouch-ctrl, and Batahola ships its own
unauthenticated `control-http` plugin for development. Two more network
interfaces are wanted: a browser UI, so the device can be configured without
an app, and MQTT for Home Assistant. Rather than growing libretouch-ctrl, each
network interface becomes its own small process that only translates between
its protocol and the daemons' D-Bus interfaces:

| Process | Owns | Talks to |
|---|---|---|
| Batahola | Playback, sources, volume, and audio settings such as bass | Its `org.batahola.Control1` interface |
| libretouch-ctrl | Hardware, operating mode, display, buttons, pairing window, presets and device settings | A new D-Bus interface of its own, alongside today's API |
| libretouch-http | HTTPS JSON API, browser UI, TLS identity, client enrollment | Batahola and libretouch-ctrl over D-Bus |
| libretouch-mqtt | Home Assistant discovery and state over MQTT, with broker credentials | Batahola and libretouch-ctrl over D-Bus |

Why separate processes:

- The network-facing code (TLS, authentication, parsing) leaves the process
  that drives GPIO lines and the amplifier, so a fault there cannot take down
  button handling or amplifier sequencing.
- Each interface is optional: a device without MQTT simply does not run it,
  with no feature switches inside one daemon.
- Settings stay with the daemon that applies them, which also persists them.
  The adapters keep only their own credentials, so every interface sees the
  same state.
- Each adapter restarts and updates on its own.

What it costs, and how it is met:

- libretouch-ctrl needs a D-Bus interface for what is now reachable only
  through its HTTP API: operating mode, pairing window, presets, display and
  device settings, with change signals.
- Client enrollment stays tied to physical presence. The button window belongs
  to libretouch-ctrl, so libretouch-http asks it over D-Bus to open an
  enrollment window and learns when the user confirms; possession of network
  access alone still cannot enroll a client.
- Two more small processes. Their memory use must be measured on the 128 MB
  devices before this is final.
- The D-Bus proxies and data types the adapters share go into one small crate
  instead of being written twice.

Migration: libretouch-http takes over the existing `/api/v1` routes, TLS
identity and stored client credentials unchanged, so enrolled clients keep
working; libretouch-ctrl then drops its HTTP server. Batahola's `control-http`
plugin stays a development tool and is not installed on devices.

## Firmware updates

The network-facing daemon never opens MTD devices and never accepts an
arbitrary executable or shell command. It downloads or receives a candidate,
verifies release metadata and policy, obtains explicit user consent where
required, then passes an already identified artifact to the dedicated updater
through authenticated local IPC. The updater independently revalidates every
safety property before writing.

Progress and the point after which cancellation is unsafe are explicit IPC
events. A daemon crash must not interrupt or roll back a write already owned by
the updater. Exact update metadata, signature, rollback, and reboot policy are
still to be defined with the image/update design.

## Process security and lifecycle

libretouch-ctrl runs as a dedicated unprivileged user in the
`batahola-control`, `input`, `video`, and only the other narrowly required
groups. It receives no ambient capabilities. Privileged networking and update
work is delegated to narrow local services.

The systemd unit uses `Restart=on-failure`, `NoNewPrivileges=true`, a strict
read-only filesystem view, private temporary storage, an explicit writable
state directory, a closed capability bounding set, and a syscall filter.
D-Bus policy permits only the required Batahola control calls. Device access
is granted by udev/group policy rather than running the HTTPS server as root.

Startup is resilient to ordering: the daemon can show a local degraded state
while Batahola or networking is absent and reconnects with bounded backoff.
It reports systemd readiness only after configuration and persistent state are
valid and the coordinator is accepting events; optional adapters may still be
degraded.

## Failure rules

- Losing Batahola disables playback commands but not settings, display, or
  recovery operations; reconnection performs a full resynchronization.
- Losing the display makes the device headless; it does not restart the policy
  core.
- An invalid persistent document is quarantined and reported. It is not
  silently replaced unless a documented recovery default is safe.
- A crashed adapter task is supervised with bounded restart. Repeated failure
  becomes visible degraded state rather than a tight restart loop.
- External calls have deadlines. Timeout means unknown completion and causes
  reconciliation, not blind repetition of a potentially destructive command.

## Minimum viable product

Implement the first useful vertical path before the settings, provisioning,
pairing, and update subsystems. The recommended order is:

1. **Core and process shell.** Create the two crates, strict configuration,
   tracing, systemd unit, coordinator, pure reducer, fake adapters, and tests
   for operating-mode and button semantics. No hardware I/O belongs in this
   step.
2. **Batahola control link.** Connect with the typed zbus proxy, build the full
   playback snapshot, handle reconnection, and implement play/pause,
   next/previous, source selection, volume, suspend, and resume. Exercise it
   against Batahola's null audio backend first.
3. **Physical control and power.** Add evdev discovery and key interpretation,
   then the GPIO v2 amplifier adapter. Deliver one hardware-tested slice:
   power, play/pause, and volume buttons; plugin-initiated wake; idle standby;
   and correct amplifier shutdown/startup. This is the first headless MVP.
4. **Basic display.** Take DRM ownership after the boot splash and render only
   operating mode, volume, active source, track metadata, and degraded/error
   state. Menus and animations wait.
5. **Presets and minimal remote control.** Add atomic persistent storage, six
   preset assignments using `ActivateSourceItem`, and a small authenticated
   `/api/v1` surface for snapshot, transport, volume, power, and presets. Add
   the WebSocket revision stream only when a real client needs live updates.

At the end of step 5 the daemon is a product MVP: local and remote controls use
one policy path, standby releases the audio hardware, the display reflects the
authoritative state, and presets survive restart. Wi-Fi WPS/AP provisioning,
the on-device settings menu, Bluetooth pairing actions/events, richer catalogue
browsing, firmware updates, and kernel suspend are deliberately post-MVP.

## Test and delivery boundaries

The pure core is tested with table-driven transition tests, fake monotonic
time, and generated event sequences that check invariants such as “standby
implies Batahola suspended” and “only one foreground session owns input.” Each
adapter has contract tests against an in-memory fake; D-Bus tests use a private
bus. HTTP tests exercise the same command path as input tests.

Target integration follows the MVP order above, with a device test at every
new hardware boundary. Host tests and a successful cross-build do not confirm
DRM ownership, wake sources, amplifier shutdown, Wi-Fi mode changes, or
power-loss durability; those require explicit device tests.
