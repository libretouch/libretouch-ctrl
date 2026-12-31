# The display server

`libretouch-displayd` owns the OLED. Nothing else opens `/dev/dri/card0`.

## Why it exists

DRM master is exclusive. Exactly one process may modeset a device at a time,
and a process that holds it does not give it up politely — it gives it up by
exiting, in whatever state it happened to leave the pipe.

Before this server there were two long-lived processes that both wanted the
panel: the boot screen and `libretouch-ctrl`. That needs a handover
protocol, and the one that existed by accident failed in two different ways
inside four seconds on a real boot:

```
20:33:33  libretouch-ctrl starts
20:33:35  splash → atomic modeset: Permission denied   (boot splash still DRM master)
20:33:39  libretouch-boot-splash exits, disabling the connector on the way out
20:33:40  → publish framebuffer: Invalid argument
20:36:42  → still failing, backoff capped at 30 s, panel dark forever
```

Two processes need one agreement. Three need three. The number of pairwise
agreements grows faster than the number of processes, and each one is a
chance to leave the panel dark. One owner turns that into ordinary client
connections, which is the same reason a desktop has a compositor — the
argument does not get weaker at 128×96.

The server is deliberately **not** a UI daemon. It knows about pixels, not
about what a "pairing screen" looks like. Layout, fonts and views stay in the
client, along with their tests, so the D-Bus contract does not change every
time a screen is added.

## Interface

Bus name `org.libretouch.Display`, object `/org/libretouch/Display`,
interface `org.libretouch.Display1`.

| Member | Type | Meaning |
|---|---|---|
| `Present(ay frame)` | method | Put a frame on the panel |
| `Connect() → h` | method | A direct connection for frames, see below |
| `Blank()` | method | Panel off, keep the claim (standby) |
| `Release()` | method | Give up the panel; the server disables it |
| `Width` | `u` | 128 |
| `Height` | `u` | 96 |
| `BitsPerPixel` | `u` | 4 |
| `FrameBytes` | `u` | 6144 — size a `Present` payload from this, do not assume |
| `Brightness` | `u` | read/write: percent of the usual brightness, 1–100; stays until it is set again |
| `Phase` | `s` | `splash`, `handing-over`, `client`, `off`. Diagnostics only |

The usual brightness depends on the panel. The bootloader puts its type on the
kernel's command line: the contrast is 0x85 for `oled_type=0`, 0x9c for
`oled_type=1`, and the driver's default for anything else.

`Phase` races with your own calls by definition. Read it in a log, never
branch on it.

## The direct connection

Over D-Bus every frame passes through the broker, and one that arrives late is
shown late, which is visible when something moves. `Connect` returns one end of
a pair of datagram sockets. Frames sent there skip the broker, and carry the time
at which they are due, so they can be sent ahead. `libretouch-ctrl` uses only
this; `Present` and `Blank` remain for tools and tests.

| Bytes | Meaning |
|---|---|
| 0–7 | due time: `CLOCK_MONOTONIC` in nanoseconds, native byte order; 0 is now |
| 8–6151 | the frame, as for `Present`; without it the panel goes dark |

- A message for now replaces everything that is still waiting.
- Frames must be sent in the order in which they are due, at most 32 ahead.
- If several are due at once, only the newest is shown.
- A message of another size ends the connection.
- The panel stays tied to the D-Bus connection that called `Connect`. When it
  goes, the panel is disabled.

At `RUST_LOG=debug` the server logs, after each movement, how many frames it
showed, how many it missed, and by how much the latest was late.

## Frame format

4bpp greyscale, two pixels per byte, **even x in the high nibble**. 6144 bytes
for the whole panel.

That is exactly `DRM_FORMAT_R4`, which the kernel UAPI documents as
`[7:0] R0:R1 4:4 two pixels/byte`, and it is also the SSD1327's own layout.
Describing the wire format as anything wider would make every client produce
pixels the hardware cannot show — XRGB8888 would be 49152 bytes to carry the
same information.

The panel plane currently advertises only `DRM_FORMAT_XRGB8888`
(`ssd130x_formats[]`), so the server expands the frame before handing it to
DRM, and the driver converts it straight back down. That conversion lives in
one function, `Grey4Frame::to_xrgb8888`. Teaching `ssd130x` to accept R4
directly would delete that function and change nothing else — no client, and
no part of this contract, would notice. It is not worth a carried kernel patch
so far: the panel is animated only while a long title scrolls, which ends after
two rounds.

Both sides handle the payload as one block of bytes (`serde_bytes`). As a plain
`Vec<u8>` it would be written and read byte by byte, which costs more than
drawing the frame.

The panel's bus is slow: a whole frame takes about 25 ms at 2 MHz and 8 ms at 6 MHz. The server
therefore compares each frame with the last one and sends only the rows from the
first to the last difference. Clients always present whole frames and need not
know.

## Phases

```
                 client presents
   ┌─────────┐ ──────────────────▶ ┌──────────────┐
   │ splash  │                     │ handing-over │
   └─────────┘                     └──────────────┘
        │                                 │ bar is gone
        │ timeout, no client              ▼
        │                            ┌─────────┐
        └──────────────────────────▶ │  off    │ ◀── client gone / Release / Blank
                                     └─────────┘
                                          │ client presents
                                          ▼
                                     ┌─────────┐
                                     │ client  │
                                     └─────────┘
```

**The progress bar continues the bootloader's.** The bootloader leaves an
empty bar on the panel, and the panel driver keeps it until the first frame.
The server draws the same bar, 94 by 20 pixels with a frame of 2 and its corner
at 17, 40, and fills it up. The filled part looks like an equalizer. The name
fades in above it letter by letter, then the version from `/etc/os-release`
below.

The bar has a section for each of D-Bus, PipeWire, Batahola, `libretouch-ctrl`,
the name resolution and Bluetooth, as long as it usually takes until that
service starts. It follows the clock within a section, but does not leave it
before the service has started, so a start that hangs shows where. The bar never
becomes full on its own. `libretouch-ctrl` takes over when Bluetooth is ready,
which is last, or as soon as someone presses a button.

**Handover waits for the end of the bar.** When a client blanks the panel, the
bars of the equalizer rise to the top, then the bar and the version fade out,
and the name last. A client that presents a frame has someone waiting for it,
so everything fades out at once. Then the client gets what it asked for. Only
the newest request survives: a client is describing current state, not queueing
work.

**No client means the panel is disabled.** If the boot phase times out with
nobody connected, the panel is powered down rather than left showing a static
picture. `disable()` goes through the ssd130x `atomic_disable` path, which sends
`DISPLAY_OFF` and drops the OLED supply — a black frame would still be driving
the panel and would still burn in.

**With a client, burn-in is the client's problem.** The server does not
second-guess a client that is deliberately holding a frame up. The client
knows about standby and idle timeouts; the server does not. The splash timeout
does not fire once a client owns the panel.

**A client that dies loses the panel.** The server watches
`NameOwnerChanged`; when the owning connection vanishes the panel is disabled
rather than left lit with a frame nobody is updating.

## Startup ordering

The unit starts at `sysinit.target` with `DefaultDependencies=no`, before
`basic.target` — and deliberately **without** waiting for `dbus.service`.

The server drives the panel first and connects to the bus whenever it appears,
retrying with backoff and forever. Connecting first would mean no splash at
all on a boot where dbus is slow, and no splash ever on a boot where it fails.
Nothing about *showing* frames needs a bus; only *accepting* frames from a
client does.

If the bus never arrives, the splash timeout still disables the panel.

## Devices without a display

One image is shared by every libretouch device, and not all of them have an
OLED. Both halves are built to treat that as normal rather than as a fault.

Starting before `basic.target` also means starting before the panel driver has
necessarily probed, so "no panel" and "no panel *yet*" look identical at the
instant the server runs. It therefore polls for up to
`--wait-for-panel-seconds` (default 10) before deciding, and only then:

- **Server.** A missing card node or a card with no connected connector is
  `DisplayError::Absent`, distinct from `Unavailable`. The server logs one
  info line and **exits 0**. The unit is `Restart=on-failure`, so it stays
  stopped — `Restart=always` here would be a restart loop, once a second, for
  the life of every display-less device. A card that exists but cannot be
  driven is still a genuine failure and still restarts.
- **Client.** `[display] enabled` stays `true` in the shipped config. Every
  present fails with the bus name unowned, the display worker backs off to
  `reconnect_max_seconds` and stays there. Only the first failure of a run is
  a warning; the rest are debug, and a success logs `display recovered`. So
  the journal costs one warning per boot, not one every 30 seconds forever.

Setting `enabled = false` is a way to silence even that, not a requirement.
Nothing else in the daemon is gated on the display: no view is on the critical
path of any command.

## Client side

`libretouch-ctrl` reaches the server through `displayd.rs`, which implements
the `DisplayPort` trait. `display.rs` turns the state into a `DisplayView`, and
`display/scene.rs` draws it. A long title is drawn once, as a strip; a scrolling
step copies the part in sight.

The connection is made lazily and the proxy is dropped on any error, so the
display worker's existing reconnect-with-backoff covers a server restart
without a second retry loop being invented.

## Diagnostics

```sh
busctl --system introspect org.libretouch.Display /org/libretouch/Display
busctl --system get-property org.libretouch.Display /org/libretouch/Display \
    org.libretouch.Display1 Phase
journalctl -u libretouch-displayd -b
```

`RUST_LOG=debug` adds per-frame detail.

| Symptom | Look at |
|---|---|
| Nothing on the panel at boot | `journalctl -u libretouch-displayd`; the DRM open and mode are logged at info |
| `no display on this device; exiting` | Expected on a display-less build. On one that *has* a panel, the driver did not probe within `--wait-for-panel-seconds` |
| Splash plays, then dark | Expected with no client. `Phase` will be `off` |
| Splash never hands over | Client is not reaching the bus — check the `libretouch-display` group |
| `frame is N bytes, expected 6144` | Client packed the wrong geometry; read `FrameBytes` |
