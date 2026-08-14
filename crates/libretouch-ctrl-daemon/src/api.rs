use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use libretouch_ctrl_core::{
    Command, CommandOrigin, DeviceState, Event, OperationId, PairingCode, Preset, PresetSlot,
};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_rustls::TlsAcceptor;

use crate::config::ApiConfig;
use crate::coordinator::CoordinatorHandle;
use crate::persistence::{ApiClientRecord, PersistenceHandle, hash_token};
use crate::tls::TlsIdentity;

const MAX_BODY_BYTES: usize = 8 * 1024;
const MAX_CLIENT_NAME_BYTES: usize = 64;
const MAX_ATTEMPTS_PER_WINDOW: usize = 5;
const ATTEMPT_WINDOW: Duration = Duration::from_mins(1);

#[derive(Clone, Debug)]
pub struct PairingManager {
    inner: Arc<Mutex<Option<PairingRuntime>>>,
    attempts: Arc<Mutex<VecDeque<Instant>>>,
    fingerprint: String,
    duration: Duration,
    coordinator: Arc<Mutex<Option<CoordinatorHandle>>>,
    display_available: bool,
}

#[derive(Clone)]
struct PairingRuntime {
    operation: OperationId,
    code: PairingCode,
    expires: Instant,
}

impl std::fmt::Debug for PairingRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PairingRuntime")
            .field("operation", &self.operation)
            .field("code", &"[REDACTED]")
            .field("expires", &self.expires)
            .finish()
    }
}

impl PairingManager {
    pub fn new(fingerprint: String, duration: Duration, display_available: bool) -> Self {
        Self {
            inner: Arc::new(Mutex::new(None)),
            attempts: Arc::new(Mutex::new(VecDeque::new())),
            fingerprint,
            duration,
            coordinator: Arc::new(Mutex::new(None)),
            display_available,
        }
    }

    pub fn attach_coordinator(&self, coordinator: CoordinatorHandle) {
        *self.coordinator.lock().expect("coordinator lock poisoned") = Some(coordinator);
    }

    pub fn open(&self, operation: OperationId) -> Vec<Event> {
        if !self.display_available {
            // Refusing here is correct -- a code nobody can read is not a
            // pairing -- but it used to be silent, which is indistinguishable
            // from the trigger never having fired.
            tracing::warn!(
                ?operation,
                "pairing refused: display is disabled in config, so the code could not be shown"
            );
            return vec![Event::ApiPairingClosed { operation }];
        }
        self.attempts.lock().expect("attempt lock poisoned").clear();
        let numeric = rand::random_range(0_u32..1_000_000);
        let code = PairingCode::new(format!("{numeric:06}"))
            .expect("formatted six-digit pairing code is valid");
        tracing::info!(seconds = self.duration.as_secs(), "pairing window open");
        // The code itself is deliberately kept at debug, and only reachable
        // with RUST_LOG=debug.  `PairingCode` has a redacting Debug impl
        // precisely so it never lands in a log by accident, and that is worth
        // preserving -- but `display_available` above is a config flag rather
        // than proof the panel renders, so with a dark OLED the code exists
        // and cannot be read, and pairing is impossible with no way to see
        // why.  This is the bring-up escape hatch, off by default.
        tracing::debug!(code = %code.expose(), "pairing code issued");
        *self.inner.lock().expect("pairing lock poisoned") = Some(PairingRuntime {
            operation,
            code: code.clone(),
            expires: Instant::now() + self.duration,
        });
        let inner = self.inner.clone();
        let coordinator = self.coordinator.clone();
        let duration = self.duration;
        tokio::spawn(async move {
            tokio::time::sleep(duration).await;
            let close = {
                let mut guard = inner.lock().expect("pairing lock poisoned");
                if guard
                    .as_ref()
                    .is_some_and(|session| session.operation == operation)
                {
                    *guard = None;
                    true
                } else {
                    false
                }
            };
            if close {
                let handle = coordinator
                    .lock()
                    .expect("coordinator lock poisoned")
                    .clone();
                if let Some(handle) = handle {
                    let _ = handle.send(Event::ApiPairingClosed { operation }).await;
                }
            }
        });
        vec![Event::ApiPairingOpened {
            operation,
            code,
            certificate_fingerprint: self.fingerprint.clone(),
        }]
    }

    pub fn close(&self, operation: OperationId) {
        let mut guard = self.inner.lock().expect("pairing lock poisoned");
        if guard
            .as_ref()
            .is_some_and(|session| session.operation == operation)
        {
            *guard = None;
        }
    }

    fn consume(&self, candidate: &str) -> Result<OperationId, Problem> {
        let now = Instant::now();
        {
            let mut attempts = self.attempts.lock().expect("attempt lock poisoned");
            while attempts
                .front()
                .is_some_and(|at| now.duration_since(*at) >= ATTEMPT_WINDOW)
            {
                attempts.pop_front();
            }
            if attempts.len() >= MAX_ATTEMPTS_PER_WINDOW {
                return Err(Problem::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
            }
            attempts.push_back(now);
        }
        let mut guard = self.inner.lock().expect("pairing lock poisoned");
        let Some(session) = guard.as_ref() else {
            return Err(Problem::new(StatusCode::FORBIDDEN, "pairing_closed"));
        };
        if now >= session.expires {
            let operation = session.operation;
            *guard = None;
            let coordinator = self.coordinator.clone();
            tokio::spawn(async move {
                let handle = coordinator
                    .lock()
                    .expect("coordinator lock poisoned")
                    .clone();
                if let Some(handle) = handle {
                    let _ = handle.send(Event::ApiPairingClosed { operation }).await;
                }
            });
            return Err(Problem::new(StatusCode::FORBIDDEN, "pairing_closed"));
        }
        let valid = candidate.len() == session.code.expose().len()
            && bool::from(candidate.as_bytes().ct_eq(session.code.expose().as_bytes()));
        if !valid {
            return Err(Problem::new(
                StatusCode::UNAUTHORIZED,
                "invalid_pairing_code",
            ));
        }
        let operation = session.operation;
        *guard = None;
        Ok(operation)
    }
}

#[derive(Clone, Debug)]
struct ApiState {
    coordinator: CoordinatorHandle,
    persistence: PersistenceHandle,
    pairing: PairingManager,
    command_timeout: Duration,
    rates: Arc<Mutex<HashMap<String, (Instant, u32)>>>,
}

#[derive(Debug, Serialize)]
struct ProblemBody {
    code: &'static str,
}

#[derive(Debug)]
struct Problem {
    status: StatusCode,
    code: &'static str,
}

impl Problem {
    const fn new(status: StatusCode, code: &'static str) -> Self {
        Self { status, code }
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        (self.status, Json(ProblemBody { code: self.code })).into_response()
    }
}

#[derive(Debug, Serialize)]
struct Ack {
    revision: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PowerRequest {
    active: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VolumeRequest {
    volume: Option<f64>,
    muted: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetRequest {
    source_id: String,
    item_id: String,
    title: Option<String>,
    subtitle: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PairRequest {
    code: String,
    name: String,
}

#[derive(Serialize)]
struct PairResponse {
    client_id: String,
    token: String,
    certificate_fingerprint: String,
}

#[derive(Debug, Serialize)]
struct PresetView {
    slot: u8,
    preset: Option<Preset>,
    availability: &'static str,
}

pub async fn spawn(
    config: &ApiConfig,
    identity: TlsIdentity,
    persistence: PersistenceHandle,
    coordinator: CoordinatorHandle,
    pairing: PairingManager,
) -> std::io::Result<tokio::task::JoinHandle<()>> {
    let listener = TcpListener::bind(config.bind).await?;
    let state = ApiState {
        coordinator,
        persistence,
        pairing,
        command_timeout: Duration::from_millis(config.command_timeout_milliseconds),
        rates: Arc::new(Mutex::new(HashMap::new())),
    };
    let app = router(state);
    let acceptor = TlsAcceptor::from(identity.server_config);
    let connections = Arc::new(Semaphore::new(config.max_connections));
    Ok(tokio::spawn(async move {
        loop {
            let Ok((stream, peer)) = listener.accept().await else {
                continue;
            };
            let Ok(permit) = connections.clone().try_acquire_owned() else {
                continue;
            };
            let acceptor = acceptor.clone();
            let service = app.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let Ok(Ok(stream)) =
                    tokio::time::timeout(Duration::from_secs(5), acceptor.accept(stream)).await
                else {
                    return;
                };
                let mut builder = hyper::server::conn::http1::Builder::new();
                builder.max_headers(32).max_buf_size(16 * 1024);
                let service = TowerToHyperService::new(service);
                if let Ok(Err(error)) = tokio::time::timeout(
                    Duration::from_mins(5),
                    builder.serve_connection(TokioIo::new(stream), service),
                )
                .await
                {
                    tracing::debug!(%peer, %error, "HTTPS connection ended");
                }
            });
        }
    }))
}

fn router(state: ApiState) -> Router {
    let protected = Router::new()
        .route("/api/v1/state", get(get_state))
        .route("/api/v1/power", put(power))
        .route("/api/v1/bluetooth/pairing", post(bluetooth_pairing))
        .route("/api/v1/transport/{action}", post(transport))
        .route("/api/v1/volume", put(volume))
        .route("/api/v1/presets", get(presets))
        .route("/api/v1/presets/{slot}", put(assign_preset))
        .route("/api/v1/presets/{slot}/activate", post(activate_preset))
        .route_layer(middleware::from_fn_with_state(state.clone(), authenticate));
    protected
        .route("/api/v1/pair", post(pair))
        .method_not_allowed_fallback(|| async {
            Problem::new(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed")
        })
        .fallback(|| async { Problem::new(StatusCode::NOT_FOUND, "not_found") })
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

async fn authenticate(
    State(state): State<ApiState>,
    headers: HeaderMap,
    mut request: Request,
    next: Next,
) -> Result<Response, Problem> {
    let value = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or_else(|| Problem::new(StatusCode::UNAUTHORIZED, "authentication_required"))?;
    if value.len() > 128 {
        return Err(Problem::new(StatusCode::UNAUTHORIZED, "invalid_credential"));
    }
    let token = URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| Problem::new(StatusCode::UNAUTHORIZED, "invalid_credential"))?;
    let client_id = state
        .persistence
        .authenticate(&token)
        .ok_or_else(|| Problem::new(StatusCode::UNAUTHORIZED, "invalid_credential"))?;
    let now = Instant::now();
    {
        let mut rates = state.rates.lock().expect("rate lock poisoned");
        let rate = rates.entry(client_id.clone()).or_insert((now, 0));
        if now.duration_since(rate.0) >= Duration::from_mins(1) {
            *rate = (now, 0);
        }
        if rate.1 >= 120 {
            return Err(Problem::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
        }
        rate.1 += 1;
    }
    request.extensions_mut().insert(client_id);
    Ok(next.run(request).await)
}

async fn get_state(State(state): State<ApiState>) -> Json<DeviceState> {
    Json(state.coordinator.subscribe().borrow().clone())
}

async fn power(
    State(state): State<ApiState>,
    Extension(client): Extension<String>,
    body: Result<Json<PowerRequest>, JsonRejection>,
) -> Result<Json<Ack>, Problem> {
    let request = parse_json(body)?;
    command(&state, Command::SetActive(request.active), client).await
}

async fn bluetooth_pairing(
    State(state): State<ApiState>,
    Extension(client): Extension<String>,
) -> Result<Json<Ack>, Problem> {
    command(&state, Command::BeginBluetoothPairing, client).await
}

async fn transport(
    State(state): State<ApiState>,
    Extension(client): Extension<String>,
    Path(action): Path<String>,
) -> Result<Json<Ack>, Problem> {
    let command_value = match action.as_str() {
        "play" => Command::Play,
        "pause" => Command::Pause,
        "next" => Command::Next,
        "previous" => Command::Previous,
        _ => return Err(Problem::new(StatusCode::NOT_FOUND, "not_found")),
    };
    command(&state, command_value, client).await
}

async fn volume(
    State(state): State<ApiState>,
    Extension(client): Extension<String>,
    body: Result<Json<VolumeRequest>, JsonRejection>,
) -> Result<Json<Ack>, Problem> {
    let request = parse_json(body)?;
    if request.volume.is_none() && request.muted.is_none() {
        return Err(Problem::new(StatusCode::BAD_REQUEST, "empty_mutation"));
    }
    if request
        .volume
        .is_some_and(|value| !value.is_finite() || !(0.0..=1.0).contains(&value))
    {
        return Err(Problem::new(StatusCode::BAD_REQUEST, "invalid_volume"));
    }
    let mut acknowledgement = None;
    if let Some(value) = request.volume {
        acknowledgement = Some(command(&state, Command::SetVolume(value), client.clone()).await?);
    }
    if let Some(muted) = request.muted {
        acknowledgement = Some(command(&state, Command::SetMuted(muted), client).await?);
    }
    Ok(acknowledgement.expect("request contains at least one mutation"))
}

async fn presets(State(state): State<ApiState>) -> Json<Vec<PresetView>> {
    let current = state.coordinator.subscribe().borrow().clone();
    Json(
        current
            .presets
            .into_iter()
            .enumerate()
            .map(|(index, preset)| {
                let availability = preset.as_ref().map_or("unassigned", |preset| {
                    if current.playback.connected
                        && current
                            .playback
                            .available_sources
                            .contains(&preset.source_id)
                    {
                        "available"
                    } else {
                        "unavailable"
                    }
                });
                PresetView {
                    slot: u8::try_from(index + 1).expect("six slots fit in u8"),
                    availability,
                    preset,
                }
            })
            .collect(),
    )
}

async fn assign_preset(
    State(state): State<ApiState>,
    Extension(client): Extension<String>,
    Path(slot): Path<u8>,
    body: Result<Json<PresetRequest>, JsonRejection>,
) -> Result<Json<Ack>, Problem> {
    let slot = PresetSlot::new(slot)
        .ok_or_else(|| Problem::new(StatusCode::NOT_FOUND, "invalid_preset_slot"))?;
    let request = parse_json(body)?;
    let preset = Preset {
        source_id: request.source_id,
        item_id: request.item_id,
        title: request.title,
        subtitle: request.subtitle,
    };
    if !preset.is_valid() {
        return Err(Problem::new(StatusCode::BAD_REQUEST, "invalid_preset"));
    }
    command(&state, Command::AssignPreset { slot, preset }, client).await
}

async fn activate_preset(
    State(state): State<ApiState>,
    Extension(client): Extension<String>,
    Path(slot): Path<u8>,
) -> Result<Json<Ack>, Problem> {
    let slot = PresetSlot::new(slot)
        .ok_or_else(|| Problem::new(StatusCode::NOT_FOUND, "invalid_preset_slot"))?;
    command(&state, Command::SelectPreset(slot), client).await
}

async fn pair(
    State(state): State<ApiState>,
    body: Result<Json<PairRequest>, JsonRejection>,
) -> Result<Json<PairResponse>, Problem> {
    let request = parse_json(body)?;
    if request.name.trim().is_empty() || request.name.len() > MAX_CLIENT_NAME_BYTES {
        return Err(Problem::new(StatusCode::BAD_REQUEST, "invalid_client_name"));
    }
    let operation = state.pairing.consume(&request.code)?;
    let _ = state
        .coordinator
        .send(Event::ApiPairingClosed { operation })
        .await;
    let mut token = [0_u8; 32];
    rand::fill(&mut token);
    let mut identifier = [0_u8; 16];
    rand::fill(&mut identifier);
    let client_id = URL_SAFE_NO_PAD.encode(identifier);
    let record = ApiClientRecord {
        id: client_id.clone(),
        name: request.name,
        token_hash: hash_token(&token),
        created_at_unix_seconds: unix_seconds(),
        last_used_at_unix_seconds: None,
        revoked: false,
    };
    state
        .persistence
        .add_client(record)
        .await
        .map_err(|_| Problem::new(StatusCode::SERVICE_UNAVAILABLE, "persistence_unavailable"))?;
    Ok(Json(PairResponse {
        client_id,
        token: URL_SAFE_NO_PAD.encode(token),
        certificate_fingerprint: state.pairing.fingerprint.clone(),
    }))
}

async fn command(state: &ApiState, value: Command, client: String) -> Result<Json<Ack>, Problem> {
    let revision = tokio::time::timeout(
        state.command_timeout,
        state
            .coordinator
            .command(value, CommandOrigin::Api { client_id: client }),
    )
    .await
    .map_err(|_| Problem::new(StatusCode::GATEWAY_TIMEOUT, "coordinator_timeout"))?
    .map_err(|_| Problem::new(StatusCode::SERVICE_UNAVAILABLE, "coordinator_unavailable"))?;
    Ok(Json(Ack { revision }))
}

fn parse_json<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, Problem> {
    body.map(|Json(value)| value)
        .map_err(|_| Problem::new(StatusCode::BAD_REQUEST, "invalid_json"))
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::Body;
    use http_body_util::BodyExt as _;
    use libretouch_ctrl_core::Policy;
    use tower::ServiceExt as _;

    use super::*;
    use crate::coordinator;
    use crate::persistence::{self, StateDocument};
    use crate::ports::{FakePorts, NoopPorts};

    async fn post_bluetooth_pairing(app: &Router, bearer: &str) -> Response {
        app.clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/v1/bluetooth/pairing")
                    .header("authorization", format!("Bearer {bearer}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    #[test]
    fn request_bodies_reject_unknown_fields_and_non_finite_volume() {
        assert!(serde_json::from_str::<PowerRequest>(r#"{"active":true,"other":1}"#).is_err());
        assert!(serde_json::from_str::<VolumeRequest>(r#"{"volume":1e999}"#).is_err());
    }

    #[tokio::test]
    async fn pairing_code_is_one_use_and_headless_open_is_rejected() {
        let (coordinator, task) = coordinator::spawn(8, Policy::default(), Arc::new(NoopPorts));
        let pairing = PairingManager::new("AA:BB".into(), Duration::from_mins(1), true);
        pairing.attach_coordinator(coordinator.clone());
        let events = pairing.open(OperationId(7));
        let code = match &events[0] {
            Event::ApiPairingOpened { code, .. } => code.expose().to_owned(),
            _ => panic!("expected open event"),
        };
        assert_eq!(pairing.consume(&code).unwrap(), OperationId(7));
        assert_eq!(pairing.consume(&code).unwrap_err().code, "pairing_closed");

        let cancelled_code = match &pairing.open(OperationId(8))[0] {
            Event::ApiPairingOpened { code, .. } => code.expose().to_owned(),
            _ => panic!("expected open event"),
        };
        pairing.close(OperationId(8));
        assert_eq!(
            pairing.consume(&cancelled_code).unwrap_err().code,
            "pairing_closed"
        );

        let _stale_code = pairing.open(OperationId(9));
        let current_code = match &pairing.open(OperationId(10))[0] {
            Event::ApiPairingOpened { code, .. } => code.expose().to_owned(),
            _ => panic!("expected open event"),
        };
        pairing.close(OperationId(9));
        assert_eq!(pairing.consume(&current_code).unwrap(), OperationId(10));

        let exhausted_code = match &pairing.open(OperationId(11))[0] {
            Event::ApiPairingOpened { code, .. } => code.expose().to_owned(),
            _ => panic!("expected open event"),
        };
        let wrong_code = if exhausted_code == "999999" {
            "000000"
        } else {
            "999999"
        };
        for _ in 0..MAX_ATTEMPTS_PER_WINDOW {
            assert_eq!(
                pairing.consume(wrong_code).unwrap_err().code,
                "invalid_pairing_code"
            );
        }
        assert_eq!(
            pairing.consume(&exhausted_code).unwrap_err().code,
            "rate_limited"
        );
        let fresh_code = match &pairing.open(OperationId(12))[0] {
            Event::ApiPairingOpened { code, .. } => code.expose().to_owned(),
            _ => panic!("expected open event"),
        };
        assert_eq!(pairing.consume(&fresh_code).unwrap(), OperationId(12));

        let headless = PairingManager::new("AA:BB".into(), Duration::from_mins(1), false);
        assert!(matches!(
            headless.open(OperationId(13)).as_slice(),
            [Event::ApiPairingClosed {
                operation: OperationId(13)
            }]
        ));
        coordinator.shutdown().await.unwrap();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn router_requires_auth_pairs_once_and_sends_mutations_to_coordinator() {
        let directory =
            std::env::temp_dir().join(format!("libretouch-api-router-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        persistence::atomic_write(&directory, &StateDocument::default()).unwrap();
        let (persistence, loaded) = PersistenceHandle::start(directory.clone());
        loaded.unwrap();
        let ports = Arc::new(FakePorts::default());
        let (coordinator, task) = coordinator::spawn(8, Policy::default(), ports.clone());
        let pairing = PairingManager::new("A".repeat(64), Duration::from_mins(1), true);
        pairing.attach_coordinator(coordinator.clone());
        let app = router(ApiState {
            coordinator: coordinator.clone(),
            persistence: persistence.clone(),
            pairing: pairing.clone(),
            command_timeout: Duration::from_secs(1),
            rates: Arc::new(Mutex::new(HashMap::new())),
        });

        let unauthenticated = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/v1/state")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);

        let code = match &pairing.open(OperationId(5))[0] {
            Event::ApiPairingOpened { code, .. } => code.expose().to_owned(),
            _ => panic!("expected pairing event"),
        };
        let paired = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/v1/pair")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(r#"{{"code":"{code}","name":"owner"}}"#)))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(paired.status(), StatusCode::OK);
        let body = paired.into_body().collect().await.unwrap().to_bytes();
        let response: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let bearer = response["token"].as_str().unwrap();

        let second_pair = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/v1/pair")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(r#"{{"code":"{code}","name":"other"}}"#)))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(second_pair.status(), StatusCode::FORBIDDEN);
        assert_eq!(persistence::load(&directory).unwrap().api_clients.len(), 1);

        let pairing_window = post_bluetooth_pairing(&app, bearer).await;
        assert_eq!(pairing_window.status(), StatusCode::OK);
        let current = coordinator.subscribe();
        assert!(current.borrow().bluetooth_pairing_window.is_some());

        let mutation = app
            .oneshot(
                axum::http::Request::builder()
                    .method("PUT")
                    .uri("/api/v1/volume")
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {bearer}"))
                    .body(Body::from(r#"{"volume":0.25}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(mutation.status(), StatusCode::OK);
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if ports.seen.lock().unwrap().iter().any(|effect| {
                    matches!(
                        effect,
                        libretouch_ctrl_core::Effect::Batahola(
                            libretouch_ctrl_core::BataholaCommand::SetVolume(value)
                        ) if (*value - 0.25).abs() < f64::EPSILON
                    )
                }) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        coordinator.shutdown().await.unwrap();
        task.await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }
}
