# libretouch-http: design

*Status: implemented. See "Proposal: network interfaces as
separate adapters" in `ARCHITECTURE.md` for why the network interfaces are
separate processes.*

libretouch-http is the device's network interface for people: a versioned
REST API and a browser app built on it. The browser app has no private
endpoints; a native app could later use the same API unchanged.

## Decisions

| Topic | Decision |
|---|---|
| Process | `libretouch-http`, a separate binary and systemd service, crate `crates/libretouch-http` in this repository |
| Transport | HTTPS only, TLS 1.2+, the per-device self-signed certificate; port 443 through a systemd socket unit, the service itself unprivileged |
| API | REST, JSON, resource-oriented, under `/api/v1`; documented in an OpenAPI 3.1 file checked into the repository |
| Authorization | Clients enroll by asking the device, then a person confirms with a button press on the device within 60 s. Each client gets its own revocable credential |
| Browser credential | An `HttpOnly; Secure; SameSite=Strict` cookie holding the same kind of token a native app gets as a bearer token |
| Live updates | Server-Sent Events at `/api/v1/events` |
| Browser app | Svelte + Vite, source in `web/`, built by CI into a versioned tarball; the image recipe fetches it by checksum |
| Talks to | Batahola over `org.batahola.Control1`; libretouch-ctrl over a new D-Bus interface `org.libretouch.Control1` |
| State it owns | TLS identity and enrolled clients only. Every setting lives in, and is persisted by, the daemon that applies it |

## Processes and D-Bus

```text
 browser / native app
        | HTTPS (443, socket-activated)
 +----------------+        org.batahola.Control1        +----------+
 | libretouch-http|  ------------------------------->   | Batahola |
 |  REST + SPA    |                                     +----------+
 |  TLS, clients  |        org.libretouch.Control1      +-----------------+
 +----------------+  ------------------------------->   | libretouch-ctrl |
                                                        +-----------------+
```

libretouch-http runs as its own user, `libretouch-http`, in group
`batahola-control` (Batahola's control policy) and a new group
`libretouch-control` that the bus policy of `org.libretouch.Control1` admits.

### `org.libretouch.Control1` (new, served by libretouch-ctrl)

Object `/org/libretouch/Control`, bus name `org.libretouch.Control`, on the
system bus. Properties emit `PropertiesChanged`.

| Member | Kind | Meaning |
|---|---|---|
| `Mode` | property `s`, read | `"starting"`, `"active"` or `"standby"`; a transition reports its target |
| `SetMode(s mode)` | method | request active/standby; same policy as the power key |
| `StandbyAfter` | property `u`, read/write | seconds without playback before standby, 60–86400, or 0 for never |
| `DeviceName` | property `s`, read/write | user-visible name, 1–64 bytes UTF-8; also the Bluetooth alias |
| `Product`, `Variant`, `Version` | properties `s`, read | e.g. `"SoundTouch 20"`, `"spotty"`, firmware version |
| `HasDisplay` | property `b`, read | whether the device can show codes |
| `Presets` | property `a(ysssss)`, read | slot, source id, item id, title, subtitle, availability (`"available"`, `"unavailable"`, `"empty"`) |
| `AssignPreset(y slot, s source, s item, s title, s subtitle)` | method | |
| `ClearPreset(y slot)` | method | |
| `ActivatePreset(y slot)` | method | |
| `BluetoothPairing` | property `b`, read | whether the pairing window is open |
| `OpenBluetoothPairing()` | method | opens the 60 s window, as the long press does |
| `Wifi` | property `(ssss)`, read | state, network name, IPv4 address, country |
| `ScanWifi() -> a(sisb)` | method | networks in range and saved ones: name, signal in dBm, security, saved |
| `JoinWifi(s ssid, s password, b hidden)` | method | joins and remembers a network; returns once connected |
| `ForgetWifi(s ssid)`, `SetWifiCountry(s)` | method | |
| `RequestConfirmation(s id, s name, s code)` | method | starts a 60 s confirmation: the display shows `name` and `code`, the Bluetooth LED blinks its confirm pattern. Fails with `org.libretouch.Error.Busy` if one is pending |
| `CancelConfirmation(s id)` | method | |
| `ConfirmationResult(s id, s result)` | signal | `"confirmed"`, `"rejected"`, `"expired"` |

Confirmation input: while a confirmation is pending, a short press of the
Aux/Bluetooth key confirms and a short press of the power key rejects; neither
does its usual action then. The volume keys keep working. On a device without
a display the LED pattern is the only indication.

libretouch-ctrl keeps its button policy; it does not learn anything about
HTTP, tokens or cookies.

### Batahola

Everything playback-related goes through `org.batahola.Control1` unchanged:
status, metadata, sources, transport, seek, volume, mute and `Bass`.

## REST API

Conventions:

- JSON bodies, `Content-Type: application/json`; unknown fields rejected.
- Errors are RFC 9457 problem details (`application/problem+json`) with a
  stable `type` code such as `authentication_required`, `not_found`,
  `invalid_value`, `busy`, `unavailable` (the daemon behind it is not
  running), and HTTP status to match.
- Resources are read with `GET`, replaced with `PUT`, partially updated with
  `PATCH` (JSON merge patch), and actions are `POST` to a sub-resource.
  `PUT`/`PATCH` return the new representation.
- No pagination beyond `limit` where lists can be long (browse, search).
- Every response carries `Cache-Control: no-store` except the static app.

Authentication: `Authorization: Bearer <token>` or the session cookie
`lt_session`. Requests authenticated by cookie that change state must carry
`X-Requested-With: libretouch`, which a cross-site form cannot set; CORS is
not enabled. Unauthenticated endpoints are marked *open*.

### Resources

| Method and path | Body / result |
|---|---|
| `GET /api/v1/device` *open* | `{ name, product, variant, version, has_display, api_version }`; enough for a client to recognise the device before enrolling |
| `PATCH /api/v1/device` | `{ name }` |
| `GET /api/v1/power` | `{ mode: "starting" \| "active" \| "standby", standby_after_s }` |
| `PUT /api/v1/power` | `{ mode }` |
| `PATCH /api/v1/power` | `{ standby_after_s }`: seconds without playback, 0 for never |
| `GET /api/v1/playback` | `{ status, source, track: { title, artist, album, artwork_url, duration_ms, live }, position_ms }` |
| `POST /api/v1/playback/{play,pause,stop,next,previous}` | 204 |
| `POST /api/v1/playback/seek` | `{ position_ms }` |
| `GET /api/v1/volume` | `{ level: 0..100, muted }` |
| `PATCH /api/v1/volume` | `{ level?, muted? }` |
| `GET /api/v1/sound` | `{ bass: -9..0 }` |
| `PATCH /api/v1/sound` | `{ bass }` |
| `GET /api/v1/sources` | `[ { id, name, active, connected, browsable, searchable, editable } ]` |
| `POST /api/v1/sources/{id}/activate` | 204 |
| `GET /api/v1/sources/{id}/items?path=` | `[ item ]` |
| `GET /api/v1/sources/{id}/search?q=&limit=` | `[ item ]` |
| `POST /api/v1/sources/{id}/items` | `{ path, item_id }` or `{ path, title, url }`: add to a `writable` list |
| `PATCH`, `DELETE /api/v1/sources/{id}/items/{item}?path=` | `{ title?, url? }`: change or remove a `writable` item |
| `POST /api/v1/sources/{id}/items/play` | `{ item_id }` |
| `GET /api/v1/presets` | `[ { slot: 1..6, source_id, item_id, title, subtitle, availability } ]` |
| `PUT /api/v1/presets/{slot}` | `{ source_id, item_id, title?, subtitle? }` |
| `DELETE /api/v1/presets/{slot}` | 204 |
| `POST /api/v1/presets/{slot}/activate` | 204 |
| `GET /api/v1/bluetooth` | `{ pairing: bool }` |
| `POST /api/v1/bluetooth/pairing` | 202; opens the pairing window |
| `GET`, `PATCH /api/v1/wifi` | `{ state, ssid, address, country }`; only `country` can be set |
| `GET /api/v1/wifi/networks` | scans; `[ { ssid, signal, security, saved } ]` |
| `POST /api/v1/wifi/connect` | `{ ssid, password?, hidden? }`; 204 once connected |
| `DELETE /api/v1/wifi/networks/{ssid}` | forgets a saved network |
| `GET /api/v1/clients` | `[ { id, name, kind: "app" \| "browser", created, last_used, current } ]` |
| `DELETE /api/v1/clients/{id}` | 204; revokes. Deleting `current` is logging out |
| `POST /api/v1/enrollments` *open* | see below |
| `GET /api/v1/enrollments/{id}` *open* | see below |
| `DELETE /api/v1/enrollments/{id}` *open* | cancels a pending enrollment |
| `GET /api/v1/events` | Server-Sent Events, see below |

Levels and bass use the user's scale: `level` is Batahola's volume × 100,
rounded; `bass` is Batahola's `Bass` unchanged.

### Enrollment

1. `POST /api/v1/enrollments` with `{ name, kind: "app" | "browser" }`
   returns `202 { id, code, expires_in_s: 60 }`. `code` is six digits, shown
   by the client so the user can compare it with the device's display.
   libretouch-http calls `RequestConfirmation`; if one is already pending the
   answer is `409 busy`.
2. The client polls `GET /api/v1/enrollments/{id}` (at most twice a second):
   `{ state: "pending" | "confirmed" | "rejected" | "expired" }`.
3. The first poll that sees `confirmed` creates the client and returns it,
   exactly once:
   - `kind: "app"`: `{ state: "confirmed", client_id, token,
     certificate_fingerprint }`; the app stores the token and pins the
     certificate.
   - `kind: "browser"`: `{ state: "confirmed", client_id }` and a
     `Set-Cookie: lt_session=<token>; HttpOnly; Secure; SameSite=Strict;
     Path=/; Max-Age=31536000`. The token never reaches JavaScript.
4. An enrollment id is unguessable (128 bits), lives at most 90 s, and only
   the connection-independent id is needed to poll it.

Limits: one pending enrollment at a time; at most 10 enrollment requests per
minute per source address; at most 32 enrolled clients.

Tokens are 32 random bytes, base64url; only their SHA-256 is stored. The
client store moves from libretouch-ctrl's `state.json` to libretouch-http's
own state directory (`/var/lib/libretouch-http/clients.json`), written
atomically. Existing clients are migrated once at first start (read-only
access to the old file through a group), then libretouch-ctrl stops using
them.

### Events

`GET /api/v1/events` sends one event per changed resource, named after it,
with the full new representation as data:

```text
event: volume
data: {"level":42,"muted":false}
```

Event names: `device`, `power`, `playback`, `volume`, `sound`, `sources`,
`presets`, `bluetooth`, `wifi`. On connect the server first sends every resource once,
so a client needs no separate initial fetch. A heartbeat comment every 25 s
keeps proxies and phones from closing the stream. At most 8 concurrent event
streams; the oldest is closed when a ninth arrives.

Events come from the daemons' `PropertiesChanged` signals; libretouch-http
does not poll.

## TLS and port

- The identity moves to libretouch-http: key and certificate under
  `/var/lib/libretouch-http/identity/`, taken over from libretouch-ctrl's on
  first start so the fingerprint enrolled apps pinned stays the same.
- Subject alternative names: `libretouch.local` and any configured in
  `[http] subject_alt_names`. The certificate is self-signed, so a browser
  warns once whatever the names; apps pin the fingerprint instead.
- `libretouch-http.socket` listens on `[::]:443` (`BindIPv6Only=both`) and
  hands the socket over (`sd_listen_fds`); the service has no capabilities.
- Port 80 is not served.

## Browser app

- Svelte 5 + Vite, TypeScript, in `web/`; no UI framework beyond Svelte.
  Target: small (under 100 kB gzipped), works on current mobile Safari,
  Chrome and Firefox.
- Served by libretouch-http from `/usr/share/libretouch-http/web/` at `/`;
  unknown paths outside `/api/` fall back to `index.html`. Assets with hashed
  names get long cache lifetimes, `index.html` `no-cache`.
- Strict Content-Security-Policy: `default-src 'self'`, no inline scripts.
- Screens: *Now playing* (artwork, title, transport, volume, mute, source
  picker), *Sources* (browse, search, play), *Presets* (list, assign current
  item, activate, clear), *Sound* (bass), *Bluetooth* (open pairing window),
  *Device* (name, standby, version, enrolled clients with revoke, log out).
- Not enrolled: a *Connect* screen that starts an enrollment, shows the code,
  and tells the user which button to press.
- State comes from the event stream; actions are the REST calls above.
- The API client is generated from, or checked against, the OpenAPI file so
  the app and server cannot drift.

### Build and delivery

- `npm ci && npm run build` in `web/` produces `web/dist/`.
- CI (`.github/workflows/web.yml`): on every push and PR it builds and runs
  the type check and unit tests; on `main` and on tags it packs
  `libretouch-web-<version>.tar.gz` (`<version>` = tag, or
  `0.0.0+g<shortsha>` on main) and publishes it as a release asset.
- The Yocto recipe `libretouch-ctrl` gains a package `libretouch-http` and a
  second `SRC_URI` entry for the tarball with its `sha256sum`; nothing in the
  Yocto build runs npm.
- Local development without a release: `LIBRETOUCH_WEB_TARBALL` in
  `local.conf` points the recipe at a locally built tarball
  (`file://`), overriding the release URL.

## Configuration

`/etc/libretouch-http/config.toml`, strict TOML:

```toml
[http]
# Extra subject alternative names for the certificate.
subject_alt_names = []
max_connections = 32

[web]
root = "/usr/share/libretouch-http/web"
```

## Changes to libretouch-ctrl

- Add `org.libretouch.Control1` as above, with its bus policy
  (`packaging/dbus/org.libretouch.Control.conf`) and the confirmation input
  handling.
- Remove the HTTPS server, TLS and client code once libretouch-http has taken
  them over; remove `[api]` from its configuration.

## Implementation plan

Each step ends with `cargo fmt --check`, `cargo clippy --workspace
--all-targets`, `cargo test --workspace`, and for `web/` `npm run check` and
`npm test`, all clean, and a commit.

1. **Shared crate** `crates/libretouch-control-ipc`: zbus proxy for
   `org.libretouch.Control1` and its data types.
2. **D-Bus interface in libretouch-ctrl**, with the confirmation flow and key
   handling; unit tests for the reducer, a `dbus-daemon --session` test for
   the interface.
3. **libretouch-http skeleton**: socket activation (falls back to binding
   `[::]:8443` when started outside systemd), TLS identity takeover, problem
   details, `GET /api/v1/device`.
4. **Clients and enrollment**, with the migration from libretouch-ctrl's
   store; tests for token hashing, the cookie and CSRF rules, rate limits,
   and the single-use confirmed response.
5. **Resources** one area at a time (playback, volume, sound, sources,
   presets, bluetooth, power, device, clients), each tested against a mock
   Batahola and a mock libretouch-ctrl on a private bus.
6. **Events** (SSE), with a test that a property change reaches a connected
   stream.
7. **OpenAPI file** `docs/openapi.yaml`, and a test that every route in the
   router appears in it and vice versa.
8. **Browser app** in `web/` and its CI workflow.
9. **Packaging**: service, socket, sysusers, tmpfiles, bus policy; recipe
   changes in meta-libretouch (`libretouch-http` package, tarball fetch,
   local-tarball override).
10. **libretouch-ctrl clean-up**: remove its HTTP server.
11. **Device test**: build an image and check enrollment from a browser,
    every screen, and the event stream on the Spotty and the Rhino.

## Open points

- Which key confirms on the Rhino, if its Aux/Bluetooth key differs. The
  default above applies until checked on the device.
- mDNS announcement (`_https._tcp`, Avahi or systemd-resolved) so the device
  is reachable as `<name>.local`; planned, not part of the first version.
- Wi-Fi setup and firmware updates through the API: later.
