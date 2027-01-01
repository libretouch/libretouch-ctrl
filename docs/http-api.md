# libretouch-http: design

*Status: implemented. See "Network interfaces" in
[ARCHITECTURE.md](../ARCHITECTURE.md) for why it is a separate process.*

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
| Talks to | Batahola over `org.batahola.Control1`; libretouch-ctrl over `org.libretouch.Control1` |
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
`batahola-control` (Batahola's control policy) and group
`libretouch-control`, which the bus policy of `org.libretouch.Control1` admits.

### `org.libretouch.Control1`, served by libretouch-ctrl

Object `/org/libretouch/Control`, bus name `org.libretouch.Control`, on the
system bus. Properties emit `PropertiesChanged`.

| Member | Kind | Meaning |
|---|---|---|
| `Mode` | property `s`, read | `"starting"`, `"active"` or `"standby"`; a transition reports its target |
| `SetMode(s mode)` | method | request active/standby; same policy as the power key |
| `StandbyAfter` | property `u`, read/write | seconds without playback before standby, 60–86400, or 0 for never |
| `NightMode` | property `(bqqqyys)`, read/write | enabled; begin and end in minutes after midnight; minutes to fade in and out, 1–60; brightness of the display, 1–100 %; what full volume stands for, 10–100 %; IANA time zone, empty for UTC |
| `DeviceName` | property `s`, read/write | user-visible name, 1–64 bytes UTF-8; also the Bluetooth alias |
| `Product`, `Variant`, `Version` | properties `s`, read | e.g. `"SoundTouch 20"`, `"spotty"`, firmware version |
| `HasDisplay` | property `b`, read | whether the device can show codes |
| `Presets` | property `a(yssssss)`, read | slot, source id, item id, title, subtitle, address of a picture, availability (`"available"`, `"unavailable"`, `"empty"`) |
| `AssignPreset(y slot, s source, s item, s title, s subtitle, s artwork)` | method | without a picture, it is learned when the preset plays |
| `ClearPreset(y slot)` | method | |
| `SwapPresets(y slot, y other)` | method | either may be empty |
| `ActivatePreset(y slot)` | method | |
| `BluetoothPairing` | property `b`, read | whether the pairing window is open |
| `OpenBluetoothPairing()` | method | opens the 60 s window, as the long press does |
| `BluetoothDevices` | property `a(ssbb)`, read | the paired devices: address, name, connected, stays connected in standby |
| `SetBluetoothStaysConnected(s address, b)` | method | whether a paired device stays connected in standby |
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
status, metadata, sources and their lists, transport, seek, volume, mute and
`Bass`. The client side is declared in `crates/libretouch-http/src/batahola.rs`.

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
| `GET /api/v1/night` | `{ enabled, start: "HH:MM", end: "HH:MM", fade_min: 1..60, brightness: 1..100, volume: 10..100, time_zone }`; `volume` is what full volume stands for at night, so `level` in `/volume` keeps its number |
| `PATCH /api/v1/night` | any of these. The speaker does not know its time zone, so send it along with the times |
| `GET /api/v1/playback` | `{ status, source, track: { id, title, artist, album, station, artwork_url, duration_ms, live }, position_ms }`; `position_ms` is where playback was at the time of the answer. While playing it goes on by itself, and `events` reports only jumps. `station` is the radio station if it says what it plays; if not, `title` is the station |
| `GET /api/v1/artwork/{id}` | A cover or logo. `artwork_url` in a track, item, preset or source is such a path on the device; it needs the credential like everything else, and is valid until the service restarts, after which the resources carry new ones; one that comes from a phone, only while its track is on. 404 for a path the device did not make, 502 if there is no picture |
| `POST /api/v1/playback/{play,pause,stop,next,previous}` | 204 |
| `POST /api/v1/playback/seek` | `{ position_ms }` |
| `GET /api/v1/volume` | `{ level: 0..100, muted }` |
| `PATCH /api/v1/volume` | `{ level?, muted? }` |
| `GET /api/v1/sound` | `{ bass: -9..0 }` |
| `PATCH /api/v1/sound` | `{ bass }` |
| `GET /api/v1/sources` | `[ { id, name, icon, artwork_url, active, connected, browsable, searchable, editable, can_next, can_previous, can_seek } ]`; the last three tell whether `next`, `previous` and `seek` do anything, and can change while it plays |
| `POST /api/v1/sources/{id}/activate` | 204 |
| `GET /api/v1/sources/{id}/items?path=` | `[ item ]` |
| `GET /api/v1/sources/{id}/search?q=&limit=` | `[ item ]` |
| `POST /api/v1/sources/{id}/items` | `{ path, item_id }` or `{ path, title, url }`: add to a `writable` list |
| `PATCH`, `DELETE /api/v1/sources/{id}/items/{item}?path=` | `{ title?, url? }`: change or remove a `writable` item |
| `POST /api/v1/sources/{id}/items/play` | `{ item_id }` |
| `GET /api/v1/presets` | `[ { slot: 1..6, source_id, item_id, title, subtitle, artwork_url, availability } ]`; a preset without a picture of its own has the logo of its source |
| `PUT /api/v1/presets/{slot}` | `{ source_id, item_id, title?, subtitle?, artwork_url? }`; `artwork_url` as in the item or track. Without it, the device adds the picture when the preset plays |
| `DELETE /api/v1/presets/{slot}` | 204 |
| `POST /api/v1/presets/{slot}/activate` | 204 |
| `POST /api/v1/presets/{slot}/swap` | `{ with: 1..6 }`; exchanges what the two slots have, either may be empty |
| `GET /api/v1/bluetooth` | `{ pairing: bool, devices: [{ address, name, connected, stay_connected }] }` |
| `POST /api/v1/bluetooth/pairing` | 202; opens the pairing window |
| `PATCH /api/v1/bluetooth/devices/{address}` | `{ stay_connected: bool }`: whether it stays connected in standby |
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
clients are kept in `/var/lib/libretouch-http/clients.json`, written
atomically. Clients enrolled with libretouch-ctrl's former HTTPS API are taken
over once: the service copies the old files on its first start.

### Events

`GET /api/v1/events` sends one event per changed resource, named after it,
with the full new representation as data:

```text
event: volume
data: {"level":42,"muted":false}
```

Event names: `device`, `power`, `night`, `playback`, `volume`, `sound`,
`sources`, `presets`, `bluetooth`, `wifi`. On connect the server first sends every
resource once, so a client needs no separate initial fetch. After 15 s without a change it
sends a `ping` event, by which a client can tell a quiet stream from a dead
one. At most 8 concurrent event
streams; the oldest is closed when a ninth arrives.

Events come from the daemons' `PropertiesChanged` signals; libretouch-http
does not poll.

## TLS and port

- Key and certificate are generated on the device and kept under
  `/var/lib/libretouch-http/identity/`. Those of libretouch-ctrl's former
  HTTPS API are taken over, so the fingerprint that apps pinned stays the same.
- Subject alternative names: `libretouch.local` and any configured in
  `[http] subject_alt_names`. The certificate is self-signed, so a browser
  warns once whatever the names; apps pin the fingerprint instead.
- `libretouch-http.socket` listens on `[::]:443` (`BindIPv6Only=both`) and
  hands the socket over (`sd_listen_fds`); the service has no capabilities.
- Port 80 is not served, except for the sign-in page on the setup network.

## Discovery

The device announces the API with mDNS as the DNS-SD service
`_libretouch._tcp`, port 443. systemd-resolved, which runs anyway, does it from
`packaging/dnssd/libretouch-http.dnssd`, on the wired network and Wi-Fi but not
on the setup network.

The instance name is the host name, which follows the device name: a device
called "Küche" is `kueche.local`, and that is what it asks a DHCP server for
too. When several devices have the same,
systemd-resolved renames all but one (`kueche2`), so the name says
nothing lasting about a device: a client recognises it by the fingerprint of
its certificate and gets its name from `GET /api/v1/device`.

## Browser app

- Svelte 5 + Vite, TypeScript, in `web/`; no UI framework beyond Svelte.
  Target: small (under 100 kB gzipped), works on current mobile Safari,
  Chrome and Firefox.
- Served by libretouch-http from `/usr/share/libretouch-http/web/` at `/`;
  unknown paths outside `/api/` fall back to `index.html`. Assets with hashed
  names get long cache lifetimes, `index.html` `no-cache`.
- Strict Content-Security-Policy: `default-src 'self'`, no inline scripts.
- Every page has the device name and a power button in its header.
- Screens: *Playing* (artwork, title, station, transport, position, volume,
  mute, assign a preset), *Sources* (choose, browse, search, play, edit
  stations, assign presets), *Presets* (activate; swap and clear after *Edit*),
  *Settings* (bass, night mode, Bluetooth pairing, Wi-Fi, name, time until
  standby, version, enrolled clients with revoke and log out).
- What a source cannot do is not offered: next, previous, and dragging the
  position.
- Not enrolled: a *Connect* screen that starts an enrollment, shows the code,
  and tells the user which button to press.
- State comes from the event stream; actions are the REST calls above.
- The app's types are written by hand after the OpenAPI file; a test in
  libretouch-http keeps that file and the server's routes in step.

### Build and delivery

- `npm ci && npm run build` in `web/` produces `web/dist/`.
- CI (`.github/workflows/web.yml`): on every push and PR it builds and runs
  the type check and unit tests; on `main` and on tags it packs
  `libretouch-web-<version>.tar.gz` (`<version>` = tag, or
  `0.0.0+g<shortsha>` on main) and publishes it as a release asset.
- The Yocto recipe fetches that tarball by checksum (`LIBRETOUCH_WEB_TARBALL`,
  `LIBRETOUCH_WEB_SHA256`); nothing in the Yocto build runs npm.
- For local development, `LIBRETOUCH_WEB_DIR` in `local.conf` names a local
  `web/dist/` and wins over the tarball.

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

## Open points

- Which key confirms on the Rhino, if its Aux/Bluetooth key differs. The
  default above applies until checked on the device.
- Firmware updates through the API.
