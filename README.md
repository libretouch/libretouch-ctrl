# libretouch-ctrl

This is the control daemon for libretouch devices. It is responsible for the
complete device management.

The intended process boundaries, state model, and implementation structure are
defined in [ARCHITECTURE.md](ARCHITECTURE.md).

MVP Stages 1 through 5 are implemented: the workspace contains the pure policy
reducer, bounded coordinator, strict configuration loader, service packaging,
a typed, reconnecting Batahola `Control1` adapter, identity-and-capability-based
evdev input handling, GPIO character-device ABI v2 amplifier control, and a
pure now-playing renderer backed by a reconnecting safe Rust DRM/KMS adapter,
atomic versioned preset/client persistence, stable per-device TLS identity,
physical-window client pairing, offline client provisioning, and an
authenticated HTTPS JSON API. The
input, GPIO, and DRM adapters still require target hardware validation; the
build host has no relevant device nodes, so connector selection, splash
handoff, modesetting, legibility, and physical blanking have not been proven on
a libretouch device. Optional adapters intentionally disabled in configuration
are omitted from health state; only failures of enabled adapters are degraded.

libretouch-ctrl talks to Batahola only over D-Bus and builds on its own: the
client side of Batahola's `Control1` interface, including the status and
activation codes and the metadata keys, is declared in
`crates/libretouch-ctrl-daemon/src/batahola_bus.rs`, with tests pinning it to
Batahola's protocol.

A `PluginInitiated` wake stays a distinct path and deliberately does not call
`Resume`, which could restore the old source over the newly activated one. It
also completes on the amplifier alone rather than on Batahola reporting the
path unsuspended: the source is playing by the time the activation is
announced, so waiting for that report only risks a device stuck mid-wake —
one that ignores the power button and never re-arms its idle timer.

Host validation can be run without network access once dependencies are
cached:

```sh
cargo fmt --check
cargo test --workspace --offline
cargo clippy --workspace --all-targets --offline -- -D warnings
```


## State Management

Devices support two main states, "active" and "standby".

In standby, there is no audio playback, displays are powered off, amplifier
is off, and the CPU or other peripherals may be in standby or sleep modes,
depending on wakeup requirements. On activation of an audio source, the
device automatically enters active mode.

In active mode, the amplifier is on, displays are on and audio playback is
possible. After a configurable time with no active playback, the device
automatically enters standby mode.

Mode changes can also be achieved via push-buttons, IR remote, or network APIs.

## Settings

Devices with a display provide a settings menu that uses the display to show
and change important configuration options.

## Wifi

On press of a specific key combination, the device enables WPS mode. Devices
with a display will use a PIN which is shown on the display. Devices without
a display will use PBC.

On press of a different key combination, the device will create a temporary
Access Point and present a configuration web interface there that allows users
to select an SSID from scan results and enter a WPA passphrase. Provisioning
credentials are generated per device or per session and the mode times out.

## Bluetooth

Bluetooth is not pairable during normal operation. A long press of the
Aux/Bluetooth key opens a 60-second discoverable and pairable window on every
device. An already enrolled API client can open the same window with
`POST /api/v1/bluetooth/pairing`. The Bluetooth LED blinks during that window
and, after it closes, is solid while a device is connected. Devices with a
display also show the pairing PIN so it can be compared with the peer's
confirmation.

The control daemon registers BlueZ's `DisplayYesNo` agent, shows the six-digit
confirmation passkey, and trusts the peer when BlueZ authorizes its first
service connection. Batahola remains responsible for the Bluetooth audio
source and PipeWire routing; it is not a second pairing agent.

## Presets

The devices support six numbered presets which are selectable via buttons,
either directly on the device, or on the IR remote, or via a network API.
On selection of a preset, the batahola source-plugin will be activated with
the preset data.

## Display

When not showing any special menu, the display will show information about the
currently playing track, provided by batahola. The control daemon uses
Batahola's control interface; control-only plugin registration is not required
by the current protocol.

## Buttons

Apart from the presets, there are buttons to play, pause, forward, reverse,
increase volume, decrease volume, thumbs up, thumbs down, aux/bluetooth. These
button presses enter the coordinator's normal command path. The two feedback
keys are recognized as physical activity but remain reserved until Batahola
defines a corresponding rating command.

The power button switches the devices between standby and active mode. On
switching to standby mode, playback is paused in the audio player.
On switching to active mode by pressing the power button, playback is resumed.

This does not apply if transition to active mode is triggered by the audio
player starting playback, in this case an additional play command is redundant.

## Firmware updates

The control daemon supports notifying the user of firmware updates and
triggering their installation. Details are TBD.

## Network API

The control daemon provides a REST API through which its features can be
remote-controlled, for example via a smartphone app. HTTPS and bearer
authentication are mandatory whenever the API is enabled. A client is enrolled
only during a short physical-button pairing window on a device with a display;
headless devices use the offline `--provision-client` administrative command.
The API defaults to unprivileged port 8443 and uses TLS 1.2+ with a stable,
per-device self-signed certificate whose identity is pinned during pairing.
The API router, persistence, and TLS identity are host-tested. A live HTTPS
client, full daemon restart durability, and the target writable volume still
need device validation.

For a headless device, stop the daemon before editing its durable state and
provision a client locally. The bearer credential is printed exactly once:

```sh
libretouch-ctrl --provision-client owner
```
