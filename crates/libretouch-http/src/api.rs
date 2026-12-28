//! The REST API under `/api/v1` (see `docs/http-api.md` and
//! `docs/openapi.yaml`), and the browser app at every other path.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, FromRequest, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::clients::{ClientKind, ClientStore};
use crate::enroll::{EnrollError, Enrollments, Poll};
use crate::events::Streams;
use crate::ports::{
    self, BASS_MAX, BASS_MIN, Device, ItemEdit, Mode, NightView, Player, Transport,
};
use crate::problem::Problem;

/// Name of the browser session cookie.
pub const COOKIE: &str = "lt_session";
/// Cookie-authenticated requests that change state must carry this header
/// with this value: a cross-site form cannot set it.
pub const CSRF_HEADER: &str = "x-requested-with";
pub const CSRF_VALUE: &str = "libretouch";
const MAX_BODY_BYTES: usize = 8 * 1024;
const REQUESTS_PER_MINUTE: u32 = 600;
const COOKIE_MAX_AGE_SECONDS: u64 = 365 * 24 * 60 * 60;

/// The address a connection comes from.
#[derive(Debug, Clone, Copy)]
pub struct Peer(pub IpAddr);

impl Default for Peer {
    fn default() -> Self {
        Self(IpAddr::V6(Ipv6Addr::UNSPECIFIED))
    }
}

/// The client a request is authenticated as.
#[derive(Debug, Clone)]
pub struct ClientId(pub String);

#[derive(Clone)]
pub struct AppState {
    pub device: Arc<dyn Device>,
    pub player: Arc<dyn Player>,
    pub clients: ClientStore,
    pub enrollments: Enrollments,
    pub streams: Streams,
    pub fingerprint: String,
    pub web_root: Option<PathBuf>,
    rates: Arc<Mutex<HashMap<String, (Instant, u32)>>>,
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("AppState").finish_non_exhaustive()
    }
}

impl AppState {
    #[must_use]
    pub fn new(
        device: Arc<dyn Device>,
        player: Arc<dyn Player>,
        clients: ClientStore,
        fingerprint: String,
        web_root: Option<PathBuf>,
    ) -> Self {
        let enrollments = Enrollments::new(Arc::clone(&device), clients.clone());
        Self {
            device,
            player,
            clients,
            enrollments,
            streams: Streams::default(),
            fingerprint,
            web_root,
            rates: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

/// A JSON body whose rejection is a problem document.
pub struct Body<T>(pub T);

impl<T, S> FromRequest<S> for Body<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = Problem;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(request, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(rejection) => Err(json_problem(&rejection)),
        }
    }
}

fn json_problem(rejection: &JsonRejection) -> Problem {
    Problem::new(StatusCode::BAD_REQUEST, "invalid_request").detail(rejection.body_text())
}

pub fn router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/api/v1/device", axum::routing::patch(patch_device))
        .route(
            "/api/v1/power",
            get(get_power).put(put_power).patch(patch_power),
        )
        .route("/api/v1/night", get(get_night).patch(patch_night))
        .route("/api/v1/playback", get(get_playback))
        .route("/api/v1/playback/{action}", post(post_playback))
        .route("/api/v1/artwork/{id}", get(get_artwork))
        .route("/api/v1/volume", get(get_volume).patch(patch_volume))
        .route("/api/v1/sound", get(get_sound).patch(patch_sound))
        .route("/api/v1/sources", get(get_sources))
        .route("/api/v1/sources/{id}/activate", post(activate_source))
        .route("/api/v1/sources/{id}/items", get(browse).post(add_item))
        .route(
            "/api/v1/sources/{id}/items/{item}",
            axum::routing::patch(update_item).delete(remove_item),
        )
        .route("/api/v1/sources/{id}/items/play", post(play_item))
        .route("/api/v1/sources/{id}/search", get(search))
        .route("/api/v1/presets", get(get_presets))
        .route(
            "/api/v1/presets/{slot}",
            put(put_preset).delete(delete_preset),
        )
        .route("/api/v1/presets/{slot}/activate", post(activate_preset))
        .route("/api/v1/presets/{slot}/swap", post(swap_presets))
        .route("/api/v1/bluetooth", get(get_bluetooth))
        .route("/api/v1/bluetooth/pairing", post(open_pairing))
        .route(
            "/api/v1/bluetooth/devices/{address}",
            axum::routing::patch(patch_bluetooth_device),
        )
        .route("/api/v1/wifi", get(get_wifi).patch(patch_wifi))
        .route("/api/v1/wifi/networks", get(get_wifi_networks))
        .route(
            "/api/v1/wifi/networks/{ssid}",
            axum::routing::delete(forget_wifi),
        )
        .route("/api/v1/wifi/connect", post(join_wifi))
        .route("/api/v1/clients", get(get_clients))
        .route("/api/v1/clients/{id}", axum::routing::delete(delete_client))
        .route("/api/v1/events", get(events))
        .route_layer(middleware::from_fn_with_state(state.clone(), authenticate));
    let api = Router::new()
        .route("/api/v1/device", get(get_device))
        .route("/api/v1/enrollments", post(create_enrollment))
        .route(
            "/api/v1/enrollments/{id}",
            get(poll_enrollment).delete(cancel_enrollment),
        )
        .merge(protected)
        .fallback(|| async { Problem::not_found() })
        .method_not_allowed_fallback(|| async {
            Problem::new(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed")
        })
        .layer(middleware::map_response(no_store))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES));
    Router::new()
        .merge(api)
        .fallback(crate::web::serve)
        .with_state(state)
}

async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}

/// The credential of a request: a bearer token, or the session cookie.
/// Returns it with whether it came from the cookie.
fn credential(headers: &HeaderMap) -> Option<(String, bool)> {
    if let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    {
        return Some((token.trim().to_owned(), false));
    }
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| {
            let (name, value) = pair.trim().split_once('=')?;
            (name == COOKIE).then(|| (value.to_owned(), true))
        })
}

async fn authenticate(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Result<Response, Problem> {
    let (token, from_cookie) =
        credential(request.headers()).ok_or_else(Problem::unauthenticated)?;
    let client = state
        .clients
        .authenticate(&token)
        .ok_or_else(|| Problem::new(StatusCode::UNAUTHORIZED, "invalid_credential"))?;
    let safe = matches!(*request.method(), Method::GET | Method::HEAD);
    if from_cookie
        && !safe
        && request
            .headers()
            .get(CSRF_HEADER)
            .and_then(|value| value.to_str().ok())
            != Some(CSRF_VALUE)
    {
        return Err(Problem::new(StatusCode::FORBIDDEN, "csrf_check_failed"));
    }
    {
        let now = Instant::now();
        let mut rates = state.rates.lock().expect("rate lock poisoned");
        let rate = rates.entry(client.clone()).or_insert((now, 0));
        if now.duration_since(rate.0) >= Duration::from_mins(1) {
            *rate = (now, 0);
        }
        rate.1 += 1;
        if rate.1 > REQUESTS_PER_MINUTE {
            return Err(Problem::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
        }
    }
    request.extensions_mut().insert(ClientId(client));
    Ok(next.run(request).await)
}

// --- device and power ---------------------------------------------------

async fn get_device(State(state): State<AppState>) -> Result<Response, Problem> {
    Ok(Json(state.device.device().await?).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DevicePatch {
    name: Option<String>,
}

async fn patch_device(
    State(state): State<AppState>,
    Body(patch): Body<DevicePatch>,
) -> Result<Response, Problem> {
    if let Some(name) = patch.name {
        state.device.set_name(&name).await?;
    }
    get_device(State(state)).await
}

async fn get_power(State(state): State<AppState>) -> Result<Response, Problem> {
    Ok(Json(state.device.power().await?).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PowerRequest {
    mode: Mode,
}

async fn put_power(
    State(state): State<AppState>,
    Body(request): Body<PowerRequest>,
) -> Result<Response, Problem> {
    if request.mode == Mode::Starting {
        return Err(Problem::invalid("mode must be \"active\" or \"standby\""));
    }
    state.device.set_power(&request.mode).await?;
    get_power(State(state)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PowerPatch {
    standby_after_s: Option<u32>,
}

async fn patch_power(
    State(state): State<AppState>,
    Body(patch): Body<PowerPatch>,
) -> Result<Response, Problem> {
    if let Some(seconds) = patch.standby_after_s {
        state.device.set_standby_after(seconds).await?;
    }
    get_power(State(state)).await
}

async fn get_night(State(state): State<AppState>) -> Result<Response, Problem> {
    Ok(Json(state.device.night().await?).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NightPatch {
    enabled: Option<bool>,
    start: Option<String>,
    end: Option<String>,
    fade_min: Option<u16>,
    brightness: Option<u8>,
    volume: Option<u8>,
    time_zone: Option<String>,
}

async fn patch_night(
    State(state): State<AppState>,
    Body(patch): Body<NightPatch>,
) -> Result<Response, Problem> {
    let old = state.device.night().await?;
    state
        .device
        .set_night(NightView {
            enabled: patch.enabled.unwrap_or(old.enabled),
            start: patch.start.unwrap_or(old.start),
            end: patch.end.unwrap_or(old.end),
            fade_min: patch.fade_min.unwrap_or(old.fade_min),
            brightness: patch.brightness.unwrap_or(old.brightness),
            volume: patch.volume.unwrap_or(old.volume),
            time_zone: patch.time_zone.or(old.time_zone),
        })
        .await?;
    get_night(State(state)).await
}

// --- playback, volume, sound --------------------------------------------

async fn get_artwork(Path(id): Path<String>) -> Result<Response, Problem> {
    crate::artwork::serve(&id).await
}

async fn get_playback(State(state): State<AppState>) -> Result<Response, Problem> {
    Ok(Json(state.player.playback().await?).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SeekRequest {
    position_ms: u64,
}

async fn post_playback(
    State(state): State<AppState>,
    Path(action): Path<String>,
    body: axum::body::Bytes,
) -> Result<StatusCode, Problem> {
    if action == "seek" {
        let request: SeekRequest = serde_json::from_slice(&body).map_err(|error| {
            Problem::new(StatusCode::BAD_REQUEST, "invalid_request").detail(error.to_string())
        })?;
        state.player.seek(request.position_ms).await?;
        return Ok(StatusCode::NO_CONTENT);
    }
    let action = Transport::parse(&action).ok_or_else(Problem::not_found)?;
    state.player.transport(action).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_volume(State(state): State<AppState>) -> Result<Response, Problem> {
    Ok(Json(state.player.volume().await?).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VolumePatch {
    level: Option<u8>,
    muted: Option<bool>,
}

async fn patch_volume(
    State(state): State<AppState>,
    Body(patch): Body<VolumePatch>,
) -> Result<Response, Problem> {
    if patch.level.is_some_and(|level| level > 100) {
        return Err(Problem::invalid("level must be 0..=100"));
    }
    state.player.set_volume(patch.level, patch.muted).await?;
    get_volume(State(state)).await
}

async fn get_sound(State(state): State<AppState>) -> Result<Response, Problem> {
    Ok(Json(state.player.sound().await?).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SoundPatch {
    bass: Option<i32>,
}

async fn patch_sound(
    State(state): State<AppState>,
    Body(patch): Body<SoundPatch>,
) -> Result<Response, Problem> {
    if let Some(bass) = patch.bass {
        if !(BASS_MIN..=BASS_MAX).contains(&bass) {
            return Err(Problem::invalid("bass must be -9..=0"));
        }
        state.player.set_bass(bass).await?;
    }
    get_sound(State(state)).await
}

// --- sources ------------------------------------------------------------

async fn get_sources(State(state): State<AppState>) -> Result<Response, Problem> {
    Ok(Json(state.player.sources().await?).into_response())
}

async fn activate_source(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, Problem> {
    state.player.activate_source(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct BrowseQuery {
    #[serde(default)]
    path: String,
}

async fn browse(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<BrowseQuery>,
) -> Result<Response, Problem> {
    Ok(Json(state.player.browse(&id, &query.path).await?).into_response())
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    limit: Option<u32>,
}

async fn search(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<SearchQuery>,
) -> Result<Response, Problem> {
    let text = query.q.trim();
    if text.is_empty() || text.len() > 256 {
        return Err(Problem::invalid("q must be 1 to 256 bytes"));
    }
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    Ok(Json(state.player.search(&id, text, limit).await?).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlayRequest {
    item_id: String,
}

async fn play_item(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Body(request): Body<PlayRequest>,
) -> Result<StatusCode, Problem> {
    if request.item_id.is_empty() {
        return Err(Problem::invalid("item_id must not be empty"));
    }
    state.player.play_item(&id, &request.item_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// An item of the same source to copy, or a new one by title and url.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddRequest {
    path: String,
    #[serde(default)]
    item_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Serialize)]
struct Added {
    id: String,
}

async fn add_item(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Body(request): Body<AddRequest>,
) -> Result<Response, Problem> {
    let copies = request.item_id.is_some();
    let describes = request.title.is_some() && request.url.is_some();
    if copies == (request.title.is_some() || request.url.is_some()) || !(copies || describes) {
        return Err(Problem::invalid("give either item_id, or title and url"));
    }
    let edit = ItemEdit {
        item_id: request.item_id,
        title: request.title,
        url: request.url,
    };
    let id = state.player.add_item(&id, &request.path, &edit).await?;
    Ok((StatusCode::CREATED, Json(Added { id })).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateRequest {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

async fn update_item(
    State(state): State<AppState>,
    Path((id, item)): Path<(String, String)>,
    Query(query): Query<BrowseQuery>,
    Body(request): Body<UpdateRequest>,
) -> Result<StatusCode, Problem> {
    // Empty is not absent, but would not survive the bus.
    if [&request.title, &request.url]
        .into_iter()
        .flatten()
        .any(|value| value.trim().is_empty())
    {
        return Err(Problem::invalid("title and url must not be empty"));
    }
    let changes = ItemEdit {
        item_id: None,
        title: request.title,
        url: request.url,
    };
    state
        .player
        .update_item(&id, &query.path, &item, &changes)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_item(
    State(state): State<AppState>,
    Path((id, item)): Path<(String, String)>,
    Query(query): Query<BrowseQuery>,
) -> Result<StatusCode, Problem> {
    state.player.remove_item(&id, &query.path, &item).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- presets ------------------------------------------------------------

fn slot(value: u8) -> Result<u8, Problem> {
    (1..=6)
        .contains(&value)
        .then_some(value)
        .ok_or_else(Problem::not_found)
}

async fn get_presets(State(state): State<AppState>) -> Result<Response, Problem> {
    Ok(Json(ports::presets(&*state.device, &*state.player).await?).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetRequest {
    source_id: String,
    item_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    subtitle: Option<String>,
    #[serde(default)]
    artwork_url: Option<String>,
}

async fn put_preset(
    State(state): State<AppState>,
    Path(value): Path<u8>,
    Body(request): Body<PresetRequest>,
) -> Result<Response, Problem> {
    let slot = slot(value)?;
    // A preset without its picture is better than none.
    let artwork = request
        .artwork_url
        .as_deref()
        .and_then(crate::artwork::original);
    state
        .device
        .assign_preset(
            slot,
            &request.source_id,
            &request.item_id,
            request.title.as_deref().unwrap_or_default(),
            request.subtitle.as_deref().unwrap_or_default(),
            artwork.as_deref().unwrap_or_default(),
        )
        .await?;
    let presets = ports::presets(&*state.device, &*state.player).await?;
    let preset = presets
        .into_iter()
        .find(|preset| preset.slot == slot)
        .ok_or_else(Problem::not_found)?;
    Ok(Json(preset).into_response())
}

async fn delete_preset(
    State(state): State<AppState>,
    Path(value): Path<u8>,
) -> Result<StatusCode, Problem> {
    state.device.clear_preset(slot(value)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn activate_preset(
    State(state): State<AppState>,
    Path(value): Path<u8>,
) -> Result<StatusCode, Problem> {
    state.device.activate_preset(slot(value)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SwapRequest {
    with: u8,
}

async fn swap_presets(
    State(state): State<AppState>,
    Path(value): Path<u8>,
    Body(request): Body<SwapRequest>,
) -> Result<StatusCode, Problem> {
    let (one, other) = (slot(value)?, slot(request.with)?);
    state.device.swap_presets(one, other).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- bluetooth ----------------------------------------------------------

async fn get_bluetooth(State(state): State<AppState>) -> Result<Response, Problem> {
    Ok(Json(state.device.bluetooth().await?).into_response())
}

async fn open_pairing(State(state): State<AppState>) -> Result<StatusCode, Problem> {
    state.device.open_bluetooth_pairing().await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BluetoothDevicePatch {
    stay_connected: Option<bool>,
}

async fn patch_bluetooth_device(
    State(state): State<AppState>,
    Path(address): Path<String>,
    Body(patch): Body<BluetoothDevicePatch>,
) -> Result<StatusCode, Problem> {
    if let Some(stay) = patch.stay_connected {
        state
            .device
            .set_bluetooth_stay_connected(&address, stay)
            .await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

// --- wifi ---------------------------------------------------------------

async fn get_wifi(State(state): State<AppState>) -> Result<Response, Problem> {
    Ok(Json(state.device.wifi().await?).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WifiPatch {
    country: Option<String>,
}

async fn patch_wifi(
    State(state): State<AppState>,
    Body(patch): Body<WifiPatch>,
) -> Result<Response, Problem> {
    if let Some(country) = patch.country {
        state.device.set_wifi_country(&country).await?;
    }
    get_wifi(State(state)).await
}

async fn get_wifi_networks(State(state): State<AppState>) -> Result<Response, Problem> {
    Ok(Json(state.device.wifi_networks().await?).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WifiJoin {
    ssid: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    hidden: bool,
}

async fn join_wifi(
    State(state): State<AppState>,
    Body(join): Body<WifiJoin>,
) -> Result<StatusCode, Problem> {
    state
        .device
        .join_wifi(&join.ssid, &join.password, join.hidden)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn forget_wifi(
    State(state): State<AppState>,
    Path(ssid): Path<String>,
) -> Result<StatusCode, Problem> {
    state.device.forget_wifi(&ssid).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- clients ------------------------------------------------------------

#[derive(Serialize)]
struct ClientView {
    id: String,
    name: String,
    kind: ClientKind,
    created: u64,
    last_used: Option<u64>,
    current: bool,
}

async fn get_clients(
    State(state): State<AppState>,
    Extension(ClientId(current)): Extension<ClientId>,
) -> Json<Vec<ClientView>> {
    Json(
        state
            .clients
            .list()
            .into_iter()
            .map(|client| ClientView {
                current: client.id == current,
                id: client.id,
                name: client.name,
                kind: client.kind,
                created: client.created_unix,
                last_used: client.last_used_unix,
            })
            .collect(),
    )
}

async fn delete_client(
    State(state): State<AppState>,
    Extension(ClientId(current)): Extension<ClientId>,
    Path(id): Path<String>,
) -> Result<Response, Problem> {
    let removed = state.clients.revoke(&id).map_err(|error| {
        tracing::error!(%error, "could not revoke a client");
        Problem::new(StatusCode::SERVICE_UNAVAILABLE, "storage_failed")
    })?;
    if !removed {
        return Err(Problem::not_found());
    }
    tracing::info!(client = %id, "client revoked");
    let mut response = StatusCode::NO_CONTENT.into_response();
    if id == current {
        response
            .headers_mut()
            .insert(header::SET_COOKIE, clear_cookie());
    }
    Ok(response)
}

// --- enrollment ---------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnrollmentRequest {
    name: String,
    kind: ClientKind,
}

#[derive(Serialize)]
struct EnrollmentCreated {
    id: String,
    code: String,
    expires_in_s: u64,
}

fn enroll_problem(error: &EnrollError) -> Problem {
    match error {
        EnrollError::InvalidName => {
            Problem::invalid("name must be 1 to 64 bytes without control characters")
        }
        EnrollError::TooMany => Problem::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
        EnrollError::Full => Problem::new(StatusCode::CONFLICT, "too_many_clients"),
        EnrollError::Busy => Problem::new(StatusCode::CONFLICT, "busy"),
        EnrollError::Unavailable => Problem::new(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
        EnrollError::NotFound => Problem::not_found(),
        EnrollError::Store => Problem::new(StatusCode::SERVICE_UNAVAILABLE, "storage_failed"),
    }
}

async fn create_enrollment(
    State(state): State<AppState>,
    peer: Option<Extension<Peer>>,
    Body(request): Body<EnrollmentRequest>,
) -> Result<Response, Problem> {
    let Peer(address) = peer.map(|Extension(peer)| peer).unwrap_or_default();
    let created = state
        .enrollments
        .create(&request.name, request.kind, address)
        .await
        .map_err(|error| enroll_problem(&error))?;
    Ok((
        StatusCode::ACCEPTED,
        Json(EnrollmentCreated {
            id: created.id,
            code: created.code,
            expires_in_s: crate::enroll::ANSWER_WINDOW.as_secs(),
        }),
    )
        .into_response())
}

#[derive(Serialize)]
struct EnrollmentState {
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    certificate_fingerprint: Option<String>,
}

impl EnrollmentState {
    const fn plain(state: &'static str) -> Self {
        Self {
            state,
            client_id: None,
            token: None,
            certificate_fingerprint: None,
        }
    }
}

fn session_cookie(token: &str) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{COOKIE}={token}; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age={COOKIE_MAX_AGE_SECONDS}"
    ))
    .expect("a base64url token makes a valid header value")
}

fn clear_cookie() -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{COOKIE}=; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=0"
    ))
    .expect("static cookie is a valid header value")
}

async fn poll_enrollment(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, Problem> {
    let poll = state
        .enrollments
        .poll(&id)
        .map_err(|error| enroll_problem(&error))?;
    Ok(match poll {
        Poll::Pending => Json(EnrollmentState::plain("pending")).into_response(),
        Poll::Rejected => Json(EnrollmentState::plain("rejected")).into_response(),
        Poll::Expired => Json(EnrollmentState::plain("expired")).into_response(),
        Poll::Claimed => Json(EnrollmentState::plain("confirmed")).into_response(),
        Poll::Issued { issued, kind } => match kind {
            ClientKind::App => Json(EnrollmentState {
                state: "confirmed",
                client_id: Some(issued.client_id),
                token: Some(issued.token),
                certificate_fingerprint: Some(state.fingerprint.clone()),
            })
            .into_response(),
            ClientKind::Browser => {
                let mut response = Json(EnrollmentState {
                    state: "confirmed",
                    client_id: Some(issued.client_id),
                    token: None,
                    certificate_fingerprint: None,
                })
                .into_response();
                response
                    .headers_mut()
                    .insert(header::SET_COOKIE, session_cookie(&issued.token));
                response
            }
        },
    })
}

async fn cancel_enrollment(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, Problem> {
    state
        .enrollments
        .cancel(&id)
        .await
        .map_err(|error| enroll_problem(&error))?;
    Ok(StatusCode::NO_CONTENT)
}

// --- events -------------------------------------------------------------

async fn events(State(state): State<AppState>) -> impl IntoResponse {
    crate::events::stream(
        &state.streams,
        Arc::clone(&state.device),
        Arc::clone(&state.player),
    )
}

/// The routes of the router, as `METHOD path` with `{parameters}`, for the
/// test that keeps `docs/openapi.yaml` complete.
#[cfg(test)]
pub const ROUTES: &[&str] = &[
    "GET /api/v1/device",
    "PATCH /api/v1/device",
    "GET /api/v1/power",
    "PUT /api/v1/power",
    "PATCH /api/v1/power",
    "GET /api/v1/night",
    "PATCH /api/v1/night",
    "GET /api/v1/playback",
    "GET /api/v1/artwork/{id}",
    "POST /api/v1/playback/{action}",
    "GET /api/v1/volume",
    "PATCH /api/v1/volume",
    "GET /api/v1/sound",
    "PATCH /api/v1/sound",
    "GET /api/v1/sources",
    "POST /api/v1/sources/{id}/activate",
    "GET /api/v1/sources/{id}/items",
    "POST /api/v1/sources/{id}/items",
    "PATCH /api/v1/sources/{id}/items/{item}",
    "DELETE /api/v1/sources/{id}/items/{item}",
    "POST /api/v1/sources/{id}/items/play",
    "GET /api/v1/sources/{id}/search",
    "GET /api/v1/presets",
    "PUT /api/v1/presets/{slot}",
    "DELETE /api/v1/presets/{slot}",
    "POST /api/v1/presets/{slot}/activate",
    "POST /api/v1/presets/{slot}/swap",
    "GET /api/v1/bluetooth",
    "POST /api/v1/bluetooth/pairing",
    "PATCH /api/v1/bluetooth/devices/{address}",
    "GET /api/v1/wifi",
    "PATCH /api/v1/wifi",
    "GET /api/v1/wifi/networks",
    "DELETE /api/v1/wifi/networks/{ssid}",
    "POST /api/v1/wifi/connect",
    "GET /api/v1/clients",
    "DELETE /api/v1/clients/{id}",
    "POST /api/v1/enrollments",
    "GET /api/v1/enrollments/{id}",
    "DELETE /api/v1/enrollments/{id}",
    "GET /api/v1/events",
];
