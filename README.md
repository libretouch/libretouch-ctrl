# libretouch-ctrl

The programs that make a libretouch device an appliance:

| Program | Task |
|---|---|
| `libretouch-ctrl` | Device control: buttons, IR remote, standby, amplifier, presets, Bluetooth pairing, Wi-Fi, and what the display shows |
| `libretouch-displayd` | Owns the display and shows the progress bar at boot |
| `libretouch-http` | REST API and browser app over HTTPS |

Playback is the task of [Batahola](https://github.com/libretouch/batahola),
which these programs reach over D-Bus only. The repository builds on its own.

- [ARCHITECTURE.md](ARCHITECTURE.md): process boundaries, state model, and
  structure
- [docs/display-server.md](docs/display-server.md): the display server
- [docs/http-api.md](docs/http-api.md) and
  [docs/openapi.yaml](docs/openapi.yaml): the REST API
- [MVP-DESIGN.md](MVP-DESIGN.md): the plan of the first version, kept for
  reference

Host validation can be run without network access once dependencies are
cached:

```sh
cargo fmt --check
cargo test --workspace --offline
cargo clippy --workspace --all-targets --offline -- -D warnings
```

The browser app is in `web/`: `npm ci`, then `npm run check`, `npm test` and
`npm run build`.

## State Management

Devices support two main states, "active" and "standby".

In standby, there is no audio playback, displays are powered off, amplifier
is off, and the CPU or other peripherals may be in standby or sleep modes,
depending on wakeup requirements. On activation of an audio source, the
device automatically enters active mode.

In active mode, the amplifier is on, displays are on and audio playback is
possible. After a configurable time with no active playback, the device
automatically enters standby mode. The time is set in the browser app or, as a
default, with `device.idle_timeout_seconds` in the configuration file.

After booting, the device is in standby, unless a source is playing already.

Mode changes can also be achieved via push-buttons, IR remote, or network APIs.

## Settings

The device name, the time until standby, night mode, bass, presets, radio
stations and Wi-Fi are set in the browser app. A settings menu on the display is
planned.

Night mode dims the display between two times of the day and makes the speaker
quieter: it lowers what full volume stands for, so the volume keeps its number
and every setting is quieter. Both fade in and out over a time that can be set.
The time zone comes from the browser that sets it. After booting it is day until
the clock was set from the network.

## Wi-Fi

Pressing Aux and volume down together opens Wi-Fi setup on devices with a
display. A menu offers two ways; the volume keys select one and Aux starts it:

- **Any phone** (setup network): the device opens a network of its own, with a password
  generated for the session. Scan the QR code to join it. The phone then opens
  a page to choose the network on; a second QR code leads there too. This way
  comes first, as it works with every phone.
- **Android sharing** (Wi-Fi Easy Connect): scan the QR code with an Android phone that is on the
  network and supports this. The phone passes its access on.

The power key leads back to the menu and then ends the setup; it also ends by
itself after ten minutes. A
device that can be reached already, for example over Ethernet, can join a
network from the browser app.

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

A preset is assigned in the browser app, from what is playing or from the list of
a source. The *Presets* page shows them as pictures; after *Edit* there they can
be swapped and cleared.

## Display

The display shows the current track, or the codes and instructions for
pairing, Wi-Fi setup and connecting a browser. In standby it is off. When a radio
station tells what it plays, that is shown above the name of the station.

Below something with a known length, a bar shows how far it has played. The
radio has none.

A title or name too long for it scrolls through twice and then rests at its
beginning. A change of the volume shows for two seconds. To protect the panel,
a picture that stays the same moves by a pixel every minute and is dimmed after
five minutes.

## Buttons

Apart from the presets, there are buttons to play, pause, forward, reverse,
increase volume, decrease volume, thumbs up, thumbs down, aux/bluetooth. These
button presses enter the coordinator's normal command path. The two feedback
keys are recognized as physical activity but remain reserved until Batahola
defines a corresponding rating command.

The volume keys move to the next multiple of `volume_step` (5 % by default): from
32 %, up leads to 35 % and down to 30 %.

The power button switches the devices between standby and active mode. On
switching to standby mode, playback is paused in the audio player.
On switching to active mode by pressing the power button, playback is resumed.

This does not apply if transition to active mode is triggered by the audio
player starting playback, in this case an additional play command is redundant.

## Firmware updates

Planned: notifying the user of firmware updates and triggering their
installation.

## Network API and browser app

`libretouch-http`, a separate process in this repository, serves the
device's REST API and a browser app at `https://<device>/`, with the
device's own self-signed certificate. It reaches this daemon over the
`org.libretouch.Control1` D-Bus interface and Batahola over
`org.batahola.Control1`. The API is described in `docs/openapi.yaml`; the
design is in `docs/http-api.md`.

The device announces itself on the network under its own name: one called
"Küche" is found at `https://kueche.local/`, and by the
[Home Assistant integration](https://github.com/libretouch/libretouch-homeassistant).

A browser or app enrolls by asking the device: the display shows its name
and a six-digit code, the Aux key confirms and the power key denies. A
headless installation can also enroll a client offline; stop the service
first, and the bearer token is printed once:

```sh
libretouch-http --provision-client owner
```
