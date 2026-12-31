# libretouch-ctrl architecture

This repository holds the programs that make a libretouch device an
appliance. `libretouch-ctrl` is the device-policy daemon: it turns buttons,
remote requests, playback events and timers into coherent device behaviour. Two
smaller programs own what must not live in that process: `libretouch-displayd`
the panel, and `libretouch-http` the network.

None of them plays audio, decodes media, implements Bluetooth audio, or writes
firmware partitions.

Details are in [docs/display-server.md](docs/display-server.md),
[docs/http-api.md](docs/http-api.md) and
[docs/openapi.yaml](docs/openapi.yaml). [MVP-DESIGN.md](MVP-DESIGN.md) is the
historical plan of the first version. What is not built yet is listed under
[Planned](#planned).

## System boundary

```text
 browser / app
      | HTTPS
+-----------------+                              Linux input    timers
| libretouch-http |                                   |           |
+-----------------+                                   v           v
   |          |      org.libretouch.Control1     +---------------------+
   |          +--------------------------------> | libretouch-ctrl     |
   |                                             | coordinator/reducer |
   | org.batahola.Control1                       | + state snapshot    |
   v                                             +---------------------+
+----------+         org.batahola.Control1          |      |        |
| Batahola | <--------------------------------------+      |        |
+----------+                                               |        |
                          org.libretouch.Display1          |        |
+---------------------+                                    |        |
| libretouch-displayd | <----------------------------------+        |
+---------------------+                                             v
      | DRM/KMS                          BlueZ, wpa_supplicant, amplifier GPIO
      v
    panel
```

Policy stays in one process deliberately: active/standby, the display's
content, buttons, pairing and Wi-Fi setup interact heavily, while the target is
a modest embedded system (128 MB of memory). Whatever owns a security boundary
or must restart on its own is a separate process.

### Ownership

| Concern | Owner | libretouch-ctrl's role |
|---|---|---|
| Playback, source arbitration, volume, bass, metadata, and the audio graph | Batahola | A client of `org.batahola.Control1` |
| Audio samples and codec mute sequencing | PipeWire and ALSA/ASoC | Never handles PCM or bypasses the sound driver |
| Amplifier standby and fault lines | libretouch-ctrl | Drives and monitors named GPIO lines as part of operating-mode transitions |
| Buttons and IR decoding | Linux input subsystem | Reads `evdev` events and assigns user meaning |
| Device operating mode and idle policy | libretouch-ctrl | Sole authority |
| What the display shows | libretouch-ctrl | Renders frames from the state and presents them over D-Bus |
| The panel, DRM/KMS, and the progress bar at boot | libretouch-displayd | A client of `org.libretouch.Display1` |
| Wi-Fi radio, authentication, and saved networks | `wpa_supplicant` | Has it scan, join, and forget networks; runs Wi-Fi setup |
| Addresses, and DHCP in the setup network | `systemd-networkd` | None; not a network manager |
| Bluetooth audio and recent devices | Batahola's Bluetooth plugin and BlueZ | Sees them as sources through Batahola |
| Bluetooth pairing window, confirmation, and LED | libretouch-ctrl, as BlueZ's agent | Opens the window, shows the passkey, authorizes the peer, drives the LED |
| Presets, device name, time until standby | libretouch-ctrl | Applies and persists them |
| REST API, browser app, TLS identity, enrolled clients | libretouch-http | Serves `org.libretouch.Control1`; has a person confirm enrollments at the device |

Only libretouch-ctrl decides whether the appliance is active or in standby.
Batahola's `Suspend`/`Resume` methods release and restore the audio path, but
they do not own the appliance state.

## Repository structure

```text
crates/
  libretouch-ctrl-core/     pure domain state, events, commands, reducer
  libretouch-ctrl-daemon/   adapters, coordinator, configuration; the
                            libretouch-ctrl binary
  libretouch-control-ipc/   the D-Bus contract of org.libretouch.Control1,
                            shared by the daemon and its clients
  libretouch-displayd/      the display server
  libretouch-http/          the REST API; also serves the browser app
web/                        the browser app (Svelte, TypeScript)
packaging/                  systemd, D-Bus, network, sysusers, tmpfiles, udev,
                            default configuration
```

`libretouch-ctrl-core` performs no I/O and has no Tokio dependency. Given a
state and an event, it returns a new state plus effects to execute. This makes
power and input semantics testable without D-Bus, a display, or hardware.

Common to all programs: Rust edition 2024, no project-owned `unsafe`, pedantic
Clippy, `panic = "abort"`, structured tracing, a single-threaded Tokio runtime,
and zbus. Release builds are optimized for size, because program code competes
with everything else for little memory. Blocking device operations must be
short or isolated in a bounded blocking task; no adapter may stall the
coordinator.

The repository builds without any Batahola crate. `libretouch-ctrl-daemon`
(`batahola_bus.rs`) and `libretouch-http` (`batahola.rs`) each declare the
part of `org.batahola.Control1` they use, with tests pinning wire signatures,
codes and metadata keys to Batahola's protocol. Only the bus protocol couples
the repositories.

Hardware and service adapters sit behind narrow async traits, so tests can
replace each one independently.

## Event and effect model

All sources of intent produce a typed `Event` on one bounded MPSC channel:

- commands from keys, the IR remote, and `org.libretouch.Control1`;
- Batahola property changes and signals;
- expired timers;
- results of display, amplifier, Bluetooth, Wi-Fi, and persistence effects;
- startup discovery and service loss or reconnection.

One coordinator consumes these events in order. The pure reducer checks the
event against the current state and returns typed `Effect`s, such as
`Batahola(Suspend)`, `SetAmplifierStandby`, `StartWifiSetup` or `Render`.
Effect tasks report completion or failure as new events. Every long-running
effect carries an operation or generation id, so a stale result cannot
overwrite newer state.

The coordinator publishes a read-only snapshot of the state through a Tokio
`watch` channel. The display and the D-Bus interface read this snapshot; they
do not reconstruct state from other signals. Requests over D-Bus enter the same
channel as physical buttons, so all control paths have the same semantics.

No mutex is held across an external `.await`.

## State model

The state is several orthogonal machines, not one large enum.

### Operating mode

`Starting -> EnteringStandby -> Standby -> LeavingStandby -> Active -> EnteringStandby`

- **Starting** ends with Batahola's first snapshot. The device then enters
  standby, unless a source is playing already, because only this daemon
  restarted or a phone was quicker: then it becomes active.
- **Entering standby** calls Batahola's `Suspend`, which fades the source out,
  pauses it and replies once it is silent. Only then does the amplifier go to
  standby. The display is blanked.
- **Leaving standby** on a key press or request switches the amplifier on, then
  calls `Resume`, which restores the source that was active.
- **Being woken by a source** (`SourceActivated` with cause `PluginInitiated`)
  switches the amplifier on and calls neither `Play` nor `Resume`: the source
  is playing already, and `Resume` could restore the old source over it. For
  the same reason this wake is complete once the amplifier is on, without
  waiting for Batahola to report the path as unsuspended.
- **Failures** leave a safe state. If audio cannot be suspended, the device
  stays active; it must not claim standby while the sink is still held.
- **Stopping the daemon** goes through standby too, so the amplifier is never
  switched off over audio that still plays. The service is ordered after
  Batahola for this, and therefore stops before it.

### Idle timer

The timer runs while the device is active, no source is playing or buffering,
and no foreground session is open. When it expires, the device enters standby.
After every event the reducer matches the timer to the state, in one place, so
no way of becoming idle can be missed. A key press starts the time again.

The time is a user setting (`StandbyAfter`: 1 minute to 24 hours, or never).
While none is set, `device.idle_timeout_seconds` in the configuration applies.

### Playback mirror

Playback status, active source, volume, mute, metadata and position are a
cache of Batahola's `Control1`, not competing authoritative state. On
reconnection the adapter obtains a complete snapshot before accepting changes.
Position is interpolated from the last position signal and a monotonic
timestamp while playing.

### Foreground sessions

Three sessions take over the display and give keys another meaning. While one
is open, the idle timer does not run. If several are open, the first in this
list is shown:

| Session | Keys |
|---|---|
| Confirming a client's enrollment | Aux allows, power denies |
| Wi-Fi setup | Aux switches between the two ways, power ends it |
| Bluetooth pairing | any key ends it; power also does its usual action |

All of them time out. Playback state is independent of them.

## Batahola integration

libretouch-ctrl is an unregistered client of `org.batahola.Control1` in the
`batahola-control` group. It exports no source and has no PipeWire node. It
uses transport, volume and mute; source listing and activation;
`ActivateSourceItem` for presets; `Suspend` and `Resume`; and the property and
`SourceActivated` signals.

Either daemon may start, stop, or crash in any order. The adapter reconnects
with bounded backoff and resynchronizes completely.

Browsing, searching, editing lists, seeking and bass are used by libretouch-http
directly and do not pass through libretouch-ctrl.

Batahola ships its own `control-http` plugin for development. It has no
authentication and is not installed on devices.

## Input handling

Input devices are found by name and capabilities, not by `/dev/input/eventN`.
Key codes are mapped to domain actions; the mapping, chords and long presses
are configurable.

One interpreter recognizes chords, long presses and repeats:

- a chord suppresses the short presses of its keys once recognized;
- only the volume keys repeat while held;
- IR and keypad input produce the same action. What needs presence at the
  device, such as confirming a client or opening Wi-Fi setup, is accepted from
  the keypad only;
- unsupported keys are logged at debug level and otherwise ignored.

By default, a long press of Aux opens the Bluetooth pairing window, and Aux and
volume down together open Wi-Fi setup. Thumbs up and down are recognized but
do nothing until Batahola has a command for rating.

## Display

`libretouch-displayd` is the only process that opens the DRM device. It starts
early, shows the progress bar at boot, and hands the panel to the first client. It
knows about pixels, not about screens: libretouch-ctrl renders each view from
the state snapshot into a frame and presents it. Views never call Batahola or
change policy.

A device without a panel runs the same image: the server exits, and presenting
fails quietly. No command depends on the display, except that Wi-Fi setup at
the device needs one to show its codes.

## Amplifier control

The adapter requests the named `amp_enable` line, and optionally monitors
`ampfault`, through the kernel's GPIO character-device ABI v2. It never uses
`/sys/class/gpio` or global GPIO numbers. Line polarity is configuration.
libretouch-ctrl only places the amplifier in or out of standby as part of an
operating-mode transition; sequencing within the audio path belongs to the
audio driver.

## Wi-Fi

`libretouch-wifi.service` runs `wpa_supplicant` for as long as `wlan0` exists.
libretouch-ctrl talks to its control socket; `wpa_supplicant` stores the
networks under `/var/lib/libretouch-wifi/`. `systemd-networkd` assigns the
addresses. Unencrypted, WPA2 and WPA3 networks are supported. WPS is not.

There are three ways to join a network:

- **Wi-Fi Easy Connect (DPP):** the display shows a QR code, and a phone that
  is on the network passes its access on. No password is typed.
- **Setup network:** the device opens the network `libretouch-setup` on
  `setup0`, with a password generated for the session, and shows both as a QR
  code. It leads nowhere but to the device's own browser app, where the network
  is chosen.
- **Browser app or API,** when the device can be reached already, for example
  over Ethernet.

The first two are opened at the device and close after ten minutes
(`wifi.setup_seconds`).

## Bluetooth pairing

libretouch-ctrl registers the only BlueZ agent (`DisplayYesNo`). It shows the
six-digit passkey, authorizes the peer and marks it as trusted. Registration
retries across controller and bluetoothd restarts.

The adapter is otherwise neither discoverable nor pairable. A long press of
Aux, or an enrolled client, opens a window of 60 seconds. The Bluetooth LED
blinks during the window, is lit while a device is connected, and is off
otherwise.

Batahola's Bluetooth plugin registers no agent. It watches devices, maps their
PipeWire nodes to sources, and connects to recent devices when one is chosen.

Once the device is in standby, libretouch-ctrl disconnects the phones; they
stay paired. A phone that is connected opens its audio stream for any sound,
and the speaker cannot tell a notification from music, so it would wake. A
setting per device (`SetBluetoothStaysConnected`) lets it stay connected, for
those who want to wake the speaker by pressing play on the phone.

## Presets and settings

A preset contains a Batahola source id, an opaque item id returned by that
source, and cached presentation metadata. Selecting it calls
`ActivateSourceItem`; libretouch-ctrl never parses the item id. If the source
is absent, the preset is kept and reported as unavailable.

Every setting is kept by the process that applies it:

| Where | What |
|---|---|
| `/etc/libretouch-ctrl/`, `/etc/libretouch-http/` | Deployment configuration, strict TOML |
| `/var/lib/libretouch-ctrl/` | Presets, device name, time until standby |
| `/var/lib/libretouch-http/` | TLS identity, enrolled clients |
| `/var/lib/libretouch-wifi/` | Saved networks |
| Batahola's state directory | Volume, bass, radio stations |

The host name follows the device name. libretouch-ctrl has no right to change
it: it leaves the name in its state directory, and
`libretouch-hostname.service`, which runs as root for a moment at boot and
after every change, applies it and has the network asked for a lease again. The
device name as it was given goes to `/etc/machine-info`, where other programs,
such as Batahola's DLNA renderer, find it.

libretouch-ctrl's state document is versioned and written with a temporary
file, `fsync`, atomic rename and directory `fsync`. Operating mode, playback
state and timers are never persisted.

## Network interfaces

Each network interface is a small process that only translates between its
protocol and the D-Bus interfaces of the two daemons:

- The network-facing code (TLS, authentication, parsing) stays out of the
  process that drives GPIO lines and the amplifier, so a fault there cannot
  take down buttons or amplifier sequencing.
- Each interface is optional, and restarts and updates on its own.
- Interfaces keep only their own credentials. Settings stay with the daemons,
  so every interface sees the same state.

`libretouch-http` is the only one so far. It serves a versioned REST API under
`/api/v1`, an event stream, and the browser app, which uses the same API as any
other client. Only HTTPS is served, with a key generated on the device; its
self-signed certificate identifies the device to a client that pins it.

Network access alone never enrolls a client: a person confirms each one at the
device after comparing a code. Every client has its own revocable credential,
of which only a hash is stored.

The device announces the API on the network under its own name. Home Assistant
uses it like any other client: its
[integration](https://github.com/libretouch/libretouch-homeassistant) runs
there, so nothing is added on the device, whose memory is small.

Covers and logos are often plain HTTP on the local network or a file on the
device, which a browser could not load. libretouch-http therefore fetches each
picture itself and serves it under a path that only it can make, so that it is
not a proxy for any address a client names. Every source has a logo, and so
every preset has a picture.

## Process security and lifecycle

Every program runs with a read-only view of the system, a restricted set of
system calls and no more privileges than its task needs:

| Program | Runs as | Access |
|---|---|---|
| libretouch-ctrl | its own user, no capabilities | groups for Batahola's control interface, input, GPIO, display, LEDs and `wpa_supplicant` |
| libretouch-http | its own user, no capabilities, no devices | groups for the two control interfaces; port 443 comes from a systemd socket |
| libretouch-displayd | root | the DRM device |

D-Bus policy limits each interface to its group.

Startup does not depend on order. libretouch-ctrl reports readiness once its
configuration is valid and the coordinator accepts events; adapters may still
be degraded and reconnect with bounded backoff.

## Failure rules

- Losing Batahola disables playback, but not the display, settings or pairing.
- Losing the display makes the device headless; it does not restart the policy
  core.
- A state document that cannot be read is reported and left as it is. Changes
  are then not saved, rather than overwriting it.
- Repeated failure becomes a visible degraded state, not a tight restart loop.
- External calls have deadlines. A timeout means that the result is unknown,
  and leads to reconciliation rather than blind repetition.

## Testing

The core is tested with transition tests. Adapters have tests against in-memory
fakes, and the D-Bus interface against a private bus. A test keeps
`docs/openapi.yaml` and the routes of libretouch-http in step.

Host tests and a cross-build prove nothing about the panel, wake sources,
amplifier shutdown, radio, or power loss. Those need a test on a device.

## Planned

- **A settings menu** on devices with a display.
- **Firmware updates.** The network-facing process will never open flash
  devices or accept a command to run. It passes an identified artifact to a
  dedicated updater, which validates everything again before writing. An
  update inhibits standby, and a daemon crash must not interrupt a write.
  Metadata, signatures, rollback and reboot policy are still to be defined.
- **Kernel suspend** in standby, enabled per device once its wake sources have
  been verified.
- **Rating** with the thumbs keys, once Batahola has a command for it.
