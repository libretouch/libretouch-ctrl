# libretouch-ctrl MVP detailed design

> **Historical.** This was the plan of the first version and is not kept up to
> date. The display and the HTTPS API have since moved to processes of their
> own, among other changes. See [ARCHITECTURE.md](ARCHITECTURE.md) for the
> current design.

This document turns the five stages in
the architecture of that time into implementation
work. It is the handoff contract for each stage: later stages may add types and
adapters, but must not bypass the coordinator or create a second authority for
device state.

## MVP outcome

The completed MVP must provide one coherent control path for:

- power and automatic standby;
- amplifier standby through the GPIO character-device ABI v2;
- physical keypad and IR input;
- Batahola transport, source, volume, metadata, and presets;
- a small now-playing display;
- durable preset assignments and API clients;
- authenticated HTTPS control.

Wi-Fi provisioning, the settings menu, Bluetooth pairing actions/events,
firmware installation, catalogue UI, and kernel suspend are not MVP work.

## Invariants

These apply from the first stage onward.

1. The coordinator is the only writer of domain state.
2. Physical and HTTP commands enter the same `Command` path.
3. Batahola owns playback state. The local playback model is a mirror.
4. libretouch-ctrl owns operating mode and amplifier standby.
5. The amplifier uses a named GPIO line through character-device ABI v2. No
   `/sys/class/gpio`, global GPIO numbers, or shelling out to `gpioset` is
   permitted.
6. The audio driver owns codec mute and audio-path sequencing.
   libretouch-ctrl adds no mute pulses or amplifier settling delays.
7. Every asynchronous result carries an operation or generation id; stale
   results do not mutate current state.
8. External I/O has a deadline and no lock is held across it.
9. Runtime state is not persisted. Owner configuration is persisted only when
   it changes and is replaced atomically.
10. Project crates deny `unsafe`; dependencies may encapsulate platform FFI.

## Workspace and modules

The deployed result is one binary built from two crates:

```text
Cargo.toml
crates/
  libretouch-ctrl-core/
    src/
      lib.rs
      command.rs
      effect.rs
      event.rs
      reducer.rs
      state.rs
  libretouch-ctrl-daemon/
    src/
      main.rs
      config.rs
      coordinator.rs
      ports.rs
      batahola.rs
      input.rs
      amplifier.rs
      display.rs
      persistence.rs
      api.rs
      tls.rs
packaging/
  systemd/libretouch-ctrl.service
  sysusers/libretouch-ctrl.conf
  tmpfiles/libretouch-ctrl.conf
```

`libretouch-ctrl-core` contains no Tokio, zbus, HTTP, filesystem, or hardware
types. `libretouch-ctrl-daemon` translates between domain values and external
protocols. Modules may be present as tested no-op adapters before their stage
is implemented.

The workspace follows Batahola's edition, Rust version, release profile, and
lints. Dependencies are declared at workspace level. No Batahola crate is a
dependency: the D-Bus protocol is the contract, and the client side of it is
declared in this repository (`batahola_bus.rs`).

## Domain contract

Names below are normative unless implementation experience reveals a simpler
equivalent with the same ownership and testability.

```rust
pub struct DeviceState {
    pub revision: u64,
    pub operating_mode: OperatingMode,
    pub playback: PlaybackMirror,
    pub amplifier: AmplifierState,
    pub display: DisplayState,
    pub presets: [Option<Preset>; 6],
    pub pairing: Option<ApiPairingSession>,
    pub degraded: BTreeMap<Subsystem, DegradedReason>,
}

pub enum OperatingMode {
    Starting,
    Active,
    EnteringStandby { operation: OperationId },
    Standby,
    LeavingStandby { operation: OperationId, cause: WakeCause },
}

pub enum WakeCause {
    PowerButton,
    Api,
    SourcePlugin,
}

pub struct PlaybackMirror {
    pub connected: bool,
    pub suspended: bool,
    pub status: PlaybackStatus,
    pub active_source: Option<String>,
    pub volume: f64,
    pub muted: bool,
    pub metadata: TrackMetadata,
    pub position: Option<PositionAnchor>,
}

pub enum AmplifierState {
    Unknown,
    Active,
    Standby,
    Fault,
    Unavailable,
}
```

Volume entering the core is finite and clamped to `0.0..=1.0`. Source and item
ids are opaque non-empty strings. `TrackMetadata` contains only fields needed
by the MVP display and API: title, artist, album, art URL, duration, and track
id. Unknown enum values from D-Bus become conservative domain defaults and are
logged by the adapter.

Commands express user intent:

```rust
pub enum Command {
    SetActive(bool),
    TogglePower,
    PlayPause,
    Play,
    Pause,
    Next,
    Previous,
    SetVolume(f64),
    AdjustVolume(VolumeDirection),
    SetMuted(bool),
    SelectSource(String),
    SelectPreset(PresetSlot),
    BeginApiPairing,
    CancelForeground,
}
```

Each command envelope carries its `CommandOrigin` (`Keypad`, `Ir`, or an API
client id) and an optional reply channel owned by the daemon crate. Origin is
used for authorization and diagnostics, not to change transport semantics.

Events comprise commands, Batahola observations, monotonic timer events,
adapter availability/fault changes, and effect completion. Effects contain
intent only and never dependency handles:

```rust
pub enum Effect {
    Batahola(BataholaCommand),
    SetAmplifierStandby { operation: OperationId, standby: bool },
    ArmIdleTimer { generation: u64, deadline: Duration },
    CancelIdleTimer { generation: u64 },
    Render,
    Persist(PersistentState),
    OpenApiPairing { operation: OperationId },
}
```

The reducer increments `revision` only when externally observable state
changes. It returns a small ordered `Vec<Effect>`. The coordinator dispatches
effects and feeds their typed result events back through the bounded event
queue. An adapter never edits `DeviceState` directly.

## Operating-mode sequences

There is at most one power transition operation.

### Startup

1. Load and validate configuration and persistent state.
2. Start the coordinator and no-op views.
3. Acquire adapters independently and report their availability as events.
4. Obtain a complete Batahola snapshot before applying property deltas.
5. Reconcile operating mode:
   - if Batahola is suspended, request amplifier standby and publish Standby;
   - otherwise request amplifier active and publish Active;
   - if Batahola is unavailable, retain `Starting` and expose degraded state;
     do not guess playback state.
6. Report systemd readiness after the coordinator can accept commands and
   configuration/persistent state are valid. Enabled optional adapters may be
   degraded; adapters intentionally disabled by configuration are absent from
   health state.

### User-requested standby

1. `SetActive(false)` moves Active to `EnteringStandby(op)` and cancels idle.
2. If playback is Playing or Buffering, issue `Pause`; failure is reported but
   does not prevent attempting `Suspend`.
3. Issue Batahola `Suspend` and wait for method completion followed by a
   snapshot/property reconciliation showing `Suspended=true`.
4. Request standby through the `amp_enable` amplifier adapter line.
5. On success, publish Standby and blank the display. If GPIO is unavailable,
   publish Standby with amplifier degradation because the audio path is still
   released. If Batahola suspend fails, return to Active and leave the
   amplifier active.

The ordering expresses power policy only; audio-path sequencing is already
implemented by the audio driver.

### User-requested wake

1. `SetActive(true)` moves Standby to `LeavingStandby(op, cause)`.
2. Request active operation through `amp_enable`. No synthetic delay or mute
   operation follows.
3. For PowerButton or API wake, issue Batahola `Resume` after the GPIO request
   succeeds. If no source was resumable, Active with Stopped playback is valid.
4. Publish Active and render the normal view after reconciliation.
5. A GPIO failure leaves the device logically in Standby with a visible fault;
   it must not start playback into an amplifier known to remain in standby.

### Plugin-initiated wake

`SourceActivated(..., PluginInitiated)` while in Standby causes
`LeavingStandby(..., SourcePlugin)` and enables `amp_enable`, but sends neither
`Play` nor `Resume`. Batahola must atomically clear its suspended state and
discard its old resume target when it grants the plugin activation. Until that
known Batahola gap is fixed, this path is implemented and tested against a
fake but marked degraded in target integration; libretouch-ctrl must not use
`Resume` as a workaround.

### Automatic standby

The core maintains an idle generation counter. Stopped or Paused playback in
Active mode arms one deadline. Playing, Buffering, a foreground session, or an
explicit activity event increments the generation and cancels it. An
`IdleExpired(generation)` event is ignored unless the generation still matches
and all standby predicates remain true; otherwise it follows the normal
user-requested standby sequence.

## Stage 1: core and process shell

### Deliverables

- Cargo workspace, both crates, formatting and lint configuration.
- Domain state, events, effects, commands, and pure reducer.
- A bounded coordinator queue and effect-dispatch traits.
- Strict TOML configuration with `deny_unknown_fields`.
- `tracing` setup and clean SIGTERM/SIGINT shutdown.
- systemd, sysusers, and tmpfiles packaging.
- In-memory fake ports and reducer/coordinator tests.

The binary may start with every optional adapter disabled. It must remain
running, publish the required Batahola link as degraded while waiting, and shut
down cleanly. Intentionally disabled optional adapters are not degraded;
failures of enabled optional adapters are. Missing optional devices are not
startup panics.

### Configuration owned by this stage

```toml
[device]
idle_timeout_seconds = 900
volume_step = 0.05

[batahola]
bus = "system"

[input]
enabled = true

[amplifier]
enabled = true
standby_line = "amp_enable"
# The physical line enables the amplifier high, so logical standby is low.
standby_active_high = false
fault_line = "ampfault"

[display]
enabled = true
device = "/dev/dri/card0"

[api]
enabled = false
bind = "[::]:8443"
```

Defaults are conservative, but target packaging installs an explicit device
configuration. Paths may identify DRM devices; GPIOs may not be configured by
chip offset or global number. The unprivileged daemon defaults to the
non-privileged HTTPS port 8443. A deployment that requires port 443 must use a
separately designed systemd socket or reverse proxy; the MVP does not grant
`CAP_NET_BIND_SERVICE` to the daemon.

### Acceptance tests

- Every operating-mode transition and idempotent repeated command.
- Stale operation results and stale idle generations are ignored.
- Playback activity cancels idle standby.
- A command sent through a fake API origin and the corresponding key command
  produce identical effects.
- Unknown configuration keys fail startup with a useful path.
- `cargo fmt --check`, workspace tests, and pedantic Clippy pass.

## Stage 2: Batahola D-Bus control link

### Adapter contract

The adapter owns one reconnecting zbus connection and exposes:

```rust
#[async_trait]
pub trait BataholaPort: Send + Sync {
    async fn snapshot(&self) -> Result<BataholaSnapshot, PortError>;
    async fn command(&self, command: BataholaCommand) -> Result<(), PortError>;
    fn take_events(&mut self) -> Receiver<BataholaEvent>;
}
```

It uses the generated `ControlProxy` from `batahola-ipc`. It never copies D-Bus
interface definitions into this repository. The connection is system-bus by
default and supports an explicit address for private-bus tests.

On connection, the adapter subscribes before obtaining the initial snapshot,
buffers deltas during the snapshot, publishes one `Connected(snapshot)` event,
then replays newer deltas. Name-owner loss publishes `Disconnected` exactly
once and starts capped exponential backoff with jitter. Reconnection repeats a
full snapshot; old signal streams and pending calls are discarded by
generation.

The MVP maps Play, Pause, Next, Previous, Volume, Muted, ActivateSource,
ActivateSourceItem, Suspend, and Resume. Stop, source listing, metadata,
status, active source, suspended state, source activation cause, and position
are observed. D-Bus errors become stable `PortError` categories without
leaking bus error strings through the public API.

Control-only plugin registration is optional until Batahola provides its
documented SDK path. Membership in `batahola-control` and direct `Control1`
use are sufficient for the MVP.

### Acceptance tests

- Private-bus fake service covers snapshot plus a racing property change.
- Name-owner loss and return produce one disconnect and a fresh snapshot.
- Numeric status/cause decoding uses Batahola domain types.
- Commands have deadlines and a timed-out command is not automatically
  repeated.
- `SourceActivated(PluginInitiated)` produces the distinct wake event.
- Tests use Batahola's null backend where an end-to-end daemon is useful.

## Stage 3: input, amplifier, and standby

### Input adapter

Discover `/dev/input/event*` devices by evdev name and capabilities, not event
number. Match configured device rules to the keypad and `LibreTouch IR Remote`.
Open devices nonblocking and reconnect after removal. Normalize `EV_KEY`
values into press, repeat, and release before interpreting them.

The interpreter maps the kernel codes already emitted by the libretouch device
trees: power/mode, aux, presets 1-6, volume, play/pause, previous, next, and the
two programmable feedback keys. It implements chord and long-press timers in
userspace. Once a chord is recognized, component short presses are suppressed.
Only volume repeats. Device rules, key maps, chord thresholds, and long-press
thresholds are configuration with checked bounds.

### Amplifier adapter

Use the `gpiod` crate's safe GPIO character-device ABI v2 interface. Search all
`/dev/gpiochip*` devices for the configured line name and require exactly one
match. Request `amp_enable` exclusively as an output with a consumer name of
`libretouch-ctrl`. The configured active level describes the logical standby
value; callers deal only in `standby: bool`.

If configured, request `ampfault` as an input with both-edge events and publish
logical fault changes. Do not poll sysfs, invoke command-line tools, use a
global number, or add unsafe FFI locally. Losing a chip or line publishes
Unavailable and uses bounded reconnection. The systemd unit receives only the
GPIO character-device access needed by its group/device policy.

The adapter contains no mute operation, pulse, ramp, or settling timer; those
do not belong in amplifier standby control.

### Acceptance tests

- Recorded evdev sequences cover short press, long press, chord suppression,
  repeat, and device removal.
- `gpio-sim` integration tests find lines by name, set both logical values,
  reject duplicate/missing names, and receive `ampfault` edges.
- Fake-port coordinator tests cover all standby and wake sequences above,
  including failure at every step.
- Hardware test confirms the named line and its polarity, amplifier state,
  idle standby, physical wake, IR/keypad parity, and plugin-initiated wake.
- No code or packaging file contains `/sys/class/gpio` except a test that
  asserts it is prohibited.

## Stage 4: basic DRM display

### Rendering boundary

Split pure layout from DRM ownership:

```rust
pub trait Renderer {
    fn render(&mut self, view: &DisplayView, target: &mut PixelSurface);
}

#[async_trait]
pub trait DisplayPort {
    async fn show(&mut self, frame: Frame) -> Result<(), PortError>;
    async fn blank(&mut self) -> Result<(), PortError>;
}
```

`DisplayView` is derived only from `DeviceState`. The MVP has Active,
Standby/Blank, Starting, and Degraded views. Active shows source, title,
artist, volume/mute, and a small playback-state marker. It does not fetch album
art. Long strings are ellipsized deterministically; no unbounded marquee task
is created.

The DRM adapter opens the configured card after the boot-splash unit has
stopped, chooses the single connected connector and its preferred mode, creates
dumb buffers in a supported XRGB format, and performs atomic commits where the
driver supports them. It handles loss of DRM master or connector as degraded
state and retries with backoff. A disabled/headless configuration uses the
same no-op adapter used by tests.

Render requests are coalesced by revision: while a frame is being presented,
only the newest pending view is retained. Position interpolation may request a
low fixed refresh rate; metadata and volume changes render immediately.

### Acceptance tests

- Golden pixel-buffer tests for every view at the modes used by supported
  displays.
- Unicode replacement, ellipsis, empty metadata, volume bounds, and fault view.
- Fake DRM tests cover connector loss, blank, and newest-frame coalescing.
- Target test proves the splash releases DRM, ctrl obtains it, metadata is
  legible, standby blanks it, and daemon restart reacquires it.

## Stage 5: persistence, presets, and API

### Persistent documents

Store mutable state under the systemd-created
`/var/lib/libretouch-ctrl/` directory:

```text
state.json             schema version, six presets, API client records
identity/cert.pem      device certificate
identity/key.pem       mode 0600 private key
```

A preset is `{ source_id, item_id, title, subtitle }`; only the first two are
operational. Missing sources remain assigned and appear unavailable. Selecting
a preset calls `ActivateSourceItem` after waking the device if necessary.

Each document has `schema_version`. Read errors and unknown future versions
fail closed with a precise degraded reason. Writes create a same-directory
temporary file, set permissions, write and `sync_all`, rename, then sync the
directory. At most one persistence effect is in flight; a newer requested
revision is written afterwards. Secrets never enter `state.json` or logs.

### TLS and client pairing

On first start with API enabled, generate a per-device key and self-signed
certificate with SANs from configured stable names; never regenerate merely
because the address changes. Store only hashes of 256-bit random bearer
credentials, with client id, display name, creation time, and revocation
state.

An API client is enrolled only during a short `BeginApiPairing` session caused
by physical input. The display shows the one-time code and certificate
fingerprint. `POST /api/v1/pair` accepts the code once, returns one bearer
credential, closes the session, and causes the client to pin the certificate.
Pairing attempts are rate limited and constant-time compared. A headless
device has no network enrollment in the MVP; an administrator provisions a
client record offline through the durable-state tooling added with this stage.

### API

The initial API is JSON over HTTPS:

| Method and path | Purpose |
|---|---|
| `GET /api/v1/state` | Complete state snapshot and revision |
| `PUT /api/v1/power` | `{ "active": bool }` |
| `POST /api/v1/bluetooth/pairing` | Open the 60-second Bluetooth pairing window |
| `POST /api/v1/transport/{play,pause,next,previous}` | Transport intent |
| `PUT /api/v1/volume` | Absolute volume and optional mute |
| `GET /api/v1/presets` | Six assignments and availability |
| `PUT /api/v1/presets/{1..6}` | Assign source/item and labels |
| `POST /api/v1/presets/{1..6}/activate` | Select through normal command path |
| `POST /api/v1/pair` | Physical-window enrollment only |

All routes except pairing require `Authorization: Bearer`. Bodies, headers,
connections, and request rates are bounded. Mutation handlers submit a command
envelope to the coordinator and await its acknowledgement with a deadline;
they never call adapters directly. Responses contain the accepted revision.
Domain failures map to stable problem JSON codes, while detailed causes remain
in structured logs.

A WebSocket is intentionally excluded from the first MVP build. Add it after a
real client needs live state; polling `GET /state` is sufficient to validate
the ownership and authentication model.

### Acceptance tests

- Power-loss-style tests interrupt every atomic-write phase; the old or new
  complete document survives, never a partial document.
- Schema/version, permissions, unavailable presets, and coalesced writes.
- HTTPS-only server, persistent certificate identity, authentication,
  revocation, physical pairing window, one-use code, and rate limits.
- Every mutation is proven to enter the same coordinator command path as its
  physical equivalent.
- API fuzz/property tests reject oversized, malformed, non-finite, and unknown
  fields without panics.
- Target restart test confirms presets, client credentials, and certificate
  pinning survive on the actual writable volume.

## Integrated MVP validation

The final handoff is not complete at `cargo test`. It records these separately:

- host formatting, tests, and Clippy;
- private-D-Bus integration with Batahola;
- cross-build in the libretouch Yocto environment;
- device tests for evdev, GPIO, DRM, standby, and restart durability;
- limitations caused by the Batahola plugin-wake gap or unavailable hardware.

No host-only result is described as hardware-confirmed.
