# The display server

`libretouch-displayd` owns the OLED. Nothing else opens `/dev/dri/card0`.

## Why it exists

DRM master is exclusive. Exactly one process may modeset a device at a time,
and a process that holds it does not give it up politely — it gives it up by
exiting, in whatever state it happened to leave the pipe.

Before this server there were two long-lived processes that both wanted the
panel: the boot animation and `libretouch-ctrl`. That needs a handover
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
| `Blank()` | method | Panel off, keep the claim (standby) |
| `Release()` | method | Give up the panel; the server disables it |
| `Width` | `u` | 128 |
| `Height` | `u` | 96 |
| `BitsPerPixel` | `u` | 4 |
| `FrameBytes` | `u` | 6144 — size a `Present` payload from this, do not assume |
| `Phase` | `s` | `splash`, `handing-over`, `client`, `off`. Diagnostics only |

`Phase` races with your own calls by definition. Read it in a log, never
branch on it.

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
for a status display that updates a few times a second; revisit it if the
panel ever shows genuinely animated content.

## Phases

```
                 client presents
   ┌─────────┐ ──────────────────▶ ┌──────────────┐
   │ splash  │                     │ handing-over │
   └─────────┘                     └──────────────┘
        │                                 │ end of animation loop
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

**Handover waits for the loop.** A client presenting during the boot animation
does not cut it off. The frame is held and shown when the animation reaches
the end of its loop, so the transition lands on the animation's own seam. On a
52-frame logo that is the difference between a dissolve and a glitch. Only the
newest held frame survives — a client is describing current state, not
queueing work.

**No client means the panel is disabled.** If the boot phase times out with
nobody connected, the panel is powered down rather than left showing a static
logo. `disable()` goes through the ssd130x `atomic_disable` path, which sends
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

## Client side

`libretouch-ctrl` reaches the server through `displayd.rs`, which implements
the same `DisplayPort` trait the DRM code used to. `DisplayView`,
`BasicRenderer` and `view_lines` are untouched — only the transport changed.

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
| Splash plays, then dark | Expected with no client. `Phase` will be `off` |
| Splash never hands over | Client is not reaching the bus — check the `libretouch-display` group |
| `frame is N bytes, expected 6144` | Client packed the wrong geometry; read `FrameBytes` |
