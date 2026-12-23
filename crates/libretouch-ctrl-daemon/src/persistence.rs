use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use libretouch_ctrl_core::{PersistentState, Preset};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};

use crate::coordinator::CoordinatorHandle;

pub const SCHEMA_VERSION: u32 = 1;
const STATE_FILE: &str = "state.json";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiClientRecord {
    pub id: String,
    pub name: String,
    pub token_hash: String,
    pub created_at_unix_seconds: u64,
    pub last_used_at_unix_seconds: Option<u64>,
    pub revoked: bool,
}

impl std::fmt::Debug for ApiClientRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ApiClientRecord")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("token_hash", &"[REDACTED]")
            .field("created_at_unix_seconds", &self.created_at_unix_seconds)
            .field("last_used_at_unix_seconds", &self.last_used_at_unix_seconds)
            .field("revoked", &self.revoked)
            .finish()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateDocument {
    pub schema_version: u32,
    pub presets: [Option<Preset>; 6],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    pub api_clients: Vec<ApiClientRecord>,
}

impl Default for StateDocument {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            presets: std::array::from_fn(|_| None),
            device_name: None,
            api_clients: Vec::new(),
        }
    }
}

#[derive(Debug, Error)]
pub enum PersistenceError {
    #[error("persistent data path must be absolute and below filesystem root")]
    InvalidPath,
    #[error("persistent state I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("persistent state is invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("persistent schema {0} is newer than supported schema 1")]
    FutureSchema(u32),
    #[error("persistence worker stopped")]
    Stopped,
    #[error("persistent state is unavailable after a load failure")]
    Disabled,
}

#[derive(Debug)]
enum Request {
    Presets(Box<PersistentState>),
    AddClient(ApiClientRecord, oneshot::Sender<Result<(), String>>),
    Flush(oneshot::Sender<Result<(), String>>),
}

#[derive(Clone, Debug)]
pub struct PersistenceHandle {
    sender: mpsc::Sender<Request>,
    snapshot: Arc<RwLock<StateDocument>>,
    writable: bool,
    coordinator: Arc<Mutex<Option<CoordinatorHandle>>>,
}

impl PersistenceHandle {
    pub fn start(data_dir: PathBuf) -> (Self, Result<StateDocument, PersistenceError>) {
        let loaded = load(&data_dir);
        let writable = loaded.is_ok();
        let initial = loaded.as_ref().cloned().unwrap_or_default();
        let snapshot = Arc::new(RwLock::new(initial.clone()));
        let coordinator = Arc::new(Mutex::new(None::<CoordinatorHandle>));
        let worker_coordinator = coordinator.clone();
        let (sender, mut receiver) = mpsc::channel::<Request>(16);
        let worker_snapshot = snapshot.clone();
        tokio::spawn(async move {
            let mut document = initial;
            while let Some(request) = receiver.recv().await {
                let mut candidate = document.clone();
                let mut replies = Vec::new();
                let mut dirty = false;
                match request {
                    Request::Presets(state) => {
                        candidate.presets = state.presets;
                        candidate.device_name = state.device_name;
                        dirty = true;
                    }
                    Request::AddClient(client, reply) => {
                        candidate.api_clients.push(client);
                        replies.push(reply);
                        dirty = true;
                    }
                    Request::Flush(reply) => replies.push(reply),
                }
                // Drain queued preset replacements before writing. Client enrollment remains
                // durable before its response is acknowledged.
                while let Ok(request) = receiver.try_recv() {
                    match request {
                        Request::Presets(state) => {
                            candidate.presets = state.presets;
                            dirty = true;
                        }
                        Request::AddClient(client, reply) => {
                            candidate.api_clients.push(client);
                            replies.push(reply);
                            dirty = true;
                        }
                        Request::Flush(reply) => replies.push(reply),
                    }
                }
                let result = if dirty {
                    atomic_write(&data_dir, &candidate).map_err(|error| error.to_string())
                } else {
                    Ok(())
                };
                if dirty && result.is_ok() {
                    document = candidate;
                    *worker_snapshot
                        .write()
                        .expect("persistence snapshot poisoned") = document.clone();
                }
                for reply in replies {
                    let _ = reply.send(result.clone());
                }
                let status = if dirty {
                    Some(match &result {
                        Ok(()) => libretouch_ctrl_core::AdapterStatus::Available,
                        Err(error) => {
                            tracing::error!(%error, "persistent state write failed");
                            libretouch_ctrl_core::AdapterStatus::Unavailable(
                                libretouch_ctrl_core::EffectError {
                                    code: "write_failed".into(),
                                    detail: error.clone(),
                                },
                            )
                        }
                    })
                } else {
                    None
                };
                let handle = worker_coordinator
                    .lock()
                    .expect("coordinator lock poisoned")
                    .clone();
                if let (Some(handle), Some(status)) = (handle, status) {
                    let event = libretouch_ctrl_core::Event::AdapterStatus {
                        subsystem: libretouch_ctrl_core::Subsystem::Persistence,
                        status,
                    };
                    let _ =
                        tokio::time::timeout(std::time::Duration::from_secs(1), handle.send(event))
                            .await;
                }
            }
        });
        (
            Self {
                sender,
                snapshot,
                writable,
                coordinator,
            },
            loaded,
        )
    }

    pub fn attach_coordinator(&self, coordinator: CoordinatorHandle) {
        *self.coordinator.lock().expect("coordinator lock poisoned") = Some(coordinator);
    }

    pub async fn replace_presets(&self, state: PersistentState) -> Result<(), PersistenceError> {
        if !self.writable {
            return Err(PersistenceError::Disabled);
        }
        self.sender
            .send(Request::Presets(Box::new(state)))
            .await
            .map_err(|_| PersistenceError::Stopped)?;
        // Preset effects are accepted into the serialized worker. The worker reports the
        // durable write result back to coordinator health, and drains newer replacements.
        Ok(())
    }

    pub async fn add_client(&self, client: ApiClientRecord) -> Result<(), PersistenceError> {
        if !self.writable {
            return Err(PersistenceError::Disabled);
        }
        let (sender, receiver) = oneshot::channel();
        self.sender
            .send(Request::AddClient(client, sender))
            .await
            .map_err(|_| PersistenceError::Stopped)?;
        receiver
            .await
            .map_err(|_| PersistenceError::Stopped)?
            .map_err(|error| PersistenceError::Io(io::Error::other(error)))
    }

    pub async fn flush(&self) -> Result<(), PersistenceError> {
        if !self.writable {
            return Ok(());
        }
        let (sender, receiver) = oneshot::channel();
        self.sender
            .send(Request::Flush(sender))
            .await
            .map_err(|_| PersistenceError::Stopped)?;
        receiver
            .await
            .map_err(|_| PersistenceError::Stopped)?
            .map_err(|error| PersistenceError::Io(io::Error::other(error)))
    }

    pub fn authenticate(&self, token: &[u8]) -> Option<String> {
        let candidate = Sha256::digest(token);
        self.snapshot
            .read()
            .expect("persistence snapshot poisoned")
            .api_clients
            .iter()
            .fold(None, |authenticated, client| {
                let matches = URL_SAFE_NO_PAD
                    .decode(&client.token_hash)
                    .is_ok_and(|stored| {
                        stored.len() == candidate.len()
                            && bool::from(stored.as_slice().ct_eq(candidate.as_slice()))
                    });
                if matches && !client.revoked && authenticated.is_none() {
                    Some(client.id.clone())
                } else {
                    authenticated
                }
            })
    }
}

pub fn hash_token(token: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token))
}

pub fn provision_offline(
    data_dir: &Path,
    name: &str,
) -> Result<(String, String), PersistenceError> {
    let mut document = load(data_dir)?;
    let mut token = [0_u8; 32];
    rand::fill(&mut token);
    let mut identifier = [0_u8; 16];
    rand::fill(&mut identifier);
    let id = URL_SAFE_NO_PAD.encode(identifier);
    document.api_clients.push(ApiClientRecord {
        id: id.clone(),
        name: name.into(),
        token_hash: hash_token(&token),
        created_at_unix_seconds: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        last_used_at_unix_seconds: None,
        revoked: false,
    });
    atomic_write(data_dir, &document)?;
    Ok((id, URL_SAFE_NO_PAD.encode(token)))
}

pub fn load(data_dir: &Path) -> Result<StateDocument, PersistenceError> {
    validate_data_dir(data_dir)?;
    fs::create_dir_all(data_dir)?;
    fs::set_permissions(data_dir, fs::Permissions::from_mode(0o700))?;
    let path = data_dir.join(STATE_FILE);
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(StateDocument::default());
        }
        Err(error) => return Err(error.into()),
    };
    let document: StateDocument = serde_json::from_slice(&bytes)?;
    if document.schema_version > SCHEMA_VERSION {
        return Err(PersistenceError::FutureSchema(document.schema_version));
    }
    if document.schema_version != SCHEMA_VERSION {
        return Err(PersistenceError::Json(serde_json::Error::io(
            io::Error::new(io::ErrorKind::InvalidData, "unsupported old schema"),
        )));
    }
    if document
        .presets
        .iter()
        .flatten()
        .any(|preset| !preset.is_valid())
    {
        return Err(PersistenceError::Json(serde_json::Error::io(
            io::Error::new(io::ErrorKind::InvalidData, "invalid preset"),
        )));
    }
    let mut client_ids = std::collections::HashSet::new();
    if document.api_clients.iter().any(|client| {
        client.id.is_empty()
            || client.id.len() > 64
            || client.name.trim().is_empty()
            || client.name.len() > 64
            || !client_ids.insert(client.id.as_str())
            || URL_SAFE_NO_PAD
                .decode(&client.token_hash)
                .map_or(true, |hash| hash.len() != 32)
    }) {
        return Err(PersistenceError::Json(serde_json::Error::io(
            io::Error::new(io::ErrorKind::InvalidData, "invalid API client record"),
        )));
    }
    Ok(document)
}

pub fn atomic_write(data_dir: &Path, document: &StateDocument) -> Result<(), PersistenceError> {
    validate_data_dir(data_dir)?;
    fs::create_dir_all(data_dir)?;
    fs::set_permissions(data_dir, fs::Permissions::from_mode(0o700))?;
    let destination = data_dir.join(STATE_FILE);
    let temporary = data_dir.join(".state.json.tmp");
    let bytes = serde_json::to_vec_pretty(document)?;
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    let mut file = options.open(&temporary)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(&bytes)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(&temporary, destination)?;
    FileSync::directory(data_dir)?.sync_all()?;
    Ok(())
}

pub fn validate_data_dir(path: &Path) -> Result<(), PersistenceError> {
    if !path.is_absolute() {
        return Err(PersistenceError::InvalidPath);
    }
    let mut depth = 0_usize;
    for component in path.components() {
        match component {
            std::path::Component::Normal(_) => depth = depth.saturating_add(1),
            std::path::Component::ParentDir => depth = depth.saturating_sub(1),
            std::path::Component::Prefix(_)
            | std::path::Component::RootDir
            | std::path::Component::CurDir => {}
        }
    }
    if depth == 0 {
        return Err(PersistenceError::InvalidPath);
    }
    Ok(())
}

struct FileSync(fs::File);

impl FileSync {
    fn directory(path: &Path) -> io::Result<Self> {
        fs::File::open(path).map(Self)
    }

    fn sync_all(self) -> io::Result<()> {
        self.0.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use libretouch_ctrl_core::{
        Command, CommandOrigin, DeviceState, Effect, Event, Policy, PresetSlot,
    };

    use super::*;
    use crate::ports::EffectDispatcher;

    #[derive(Debug)]
    struct PersistentDispatcher(PersistenceHandle);

    #[async_trait]
    impl EffectDispatcher for PersistentDispatcher {
        async fn execute(&self, effect: Effect, _state: DeviceState) -> Vec<Event> {
            if let Effect::Persist(state) = effect {
                self.0.replace_presets(state).await.unwrap();
            }
            Vec::new()
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("libretouch-ctrl-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        path
    }

    #[test]
    fn round_trip_is_restrictive_and_whole() {
        let directory = temp_dir("persistence-round-trip");
        let document = StateDocument::default();
        atomic_write(&directory, &document).unwrap();
        assert_eq!(load(&directory).unwrap().schema_version, SCHEMA_VERSION);
        let mode = fs::metadata(directory.join(STATE_FILE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        assert!(!directory.join(".state.json.tmp").exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn future_schema_fails_closed() {
        let directory = temp_dir("persistence-schema");
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join(STATE_FILE),
            r#"{"schema_version":99,"presets":[null,null,null,null,null,null],"api_clients":[]}"#,
        )
        .unwrap();
        assert!(matches!(
            load(&directory),
            Err(PersistenceError::FutureSchema(99))
        ));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn filesystem_root_is_rejected_before_any_mutation() {
        let root = Path::new("/");
        let mode_before = fs::metadata(root).unwrap().permissions().mode();
        assert!(matches!(load(root), Err(PersistenceError::InvalidPath)));
        assert!(matches!(
            atomic_write(root, &StateDocument::default()),
            Err(PersistenceError::InvalidPath)
        ));
        assert!(matches!(
            provision_offline(root, "owner"),
            Err(PersistenceError::InvalidPath)
        ));
        assert!(matches!(
            validate_data_dir(Path::new("/tmp/..")),
            Err(PersistenceError::InvalidPath)
        ));
        for relative in ["", ".", "..", "relative/path"] {
            assert!(matches!(
                validate_data_dir(Path::new(relative)),
                Err(PersistenceError::InvalidPath)
            ));
        }
        assert!(validate_data_dir(Path::new("/tmp/libretouch-ctrl-state")).is_ok());
        assert_eq!(
            fs::metadata(root).unwrap().permissions().mode(),
            mode_before
        );
    }

    #[test]
    fn authentication_is_hash_only_and_honors_revocation() {
        let directory = temp_dir("persistence-auth");
        let token = [7_u8; 32];
        let mut document = StateDocument::default();
        document.api_clients.push(ApiClientRecord {
            id: "client".into(),
            name: "test".into(),
            token_hash: hash_token(&token),
            created_at_unix_seconds: 1,
            last_used_at_unix_seconds: None,
            revoked: false,
        });
        let revoked_token = [9_u8; 32];
        document.api_clients.push(ApiClientRecord {
            id: "revoked".into(),
            name: "revoked".into(),
            token_hash: hash_token(&revoked_token),
            created_at_unix_seconds: 1,
            last_used_at_unix_seconds: None,
            revoked: true,
        });
        atomic_write(&directory, &document).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (handle, loaded) = PersistenceHandle::start(directory.clone());
            loaded.unwrap();
            assert_eq!(handle.authenticate(&token).as_deref(), Some("client"));
            assert!(handle.authenticate(&[8_u8; 32]).is_none());
            assert!(handle.authenticate(&revoked_token).is_none());
        });
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn queued_preset_writes_coalesce_to_the_latest_complete_document() {
        let directory = temp_dir("persistence-coalesce");
        let (handle, loaded) = PersistenceHandle::start(directory.clone());
        loaded.unwrap();
        for title in ["first", "second", "latest"] {
            let preset = Preset {
                source_id: "source".into(),
                item_id: "item".into(),
                title: Some(title.into()),
                subtitle: None,
            };
            handle
                .replace_presets(PersistentState {
                    presets: [Some(preset), None, None, None, None, None],
                    device_name: None,
                })
                .await
                .unwrap();
        }
        handle.flush().await.unwrap();
        assert_eq!(
            load(&directory).unwrap().presets[0]
                .as_ref()
                .and_then(|preset| preset.title.as_deref()),
            Some("latest")
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn corrupt_state_is_not_overwritten_by_runtime_mutations() {
        let directory = temp_dir("persistence-corrupt");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join(STATE_FILE), b"not json").unwrap();
        let (handle, loaded) = PersistenceHandle::start(directory.clone());
        assert!(loaded.is_err());
        assert!(matches!(
            handle.replace_presets(PersistentState::default()).await,
            Err(PersistenceError::Disabled)
        ));
        assert_eq!(fs::read(directory.join(STATE_FILE)).unwrap(), b"not json");
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn clean_coordinator_shutdown_and_flush_persist_the_latest_preset() {
        let directory = temp_dir("persistence-clean-shutdown");
        let (persistence, loaded) = PersistenceHandle::start(directory.clone());
        loaded.unwrap();
        let (coordinator, task) = crate::coordinator::spawn(
            8,
            Policy::default(),
            Arc::new(PersistentDispatcher(persistence.clone())),
        );
        let slot = PresetSlot::new(1).unwrap();
        for title in ["old", "latest"] {
            coordinator
                .command(
                    Command::AssignPreset {
                        slot,
                        preset: Preset {
                            source_id: "source".into(),
                            item_id: "item".into(),
                            title: Some(title.into()),
                            subtitle: None,
                        },
                    },
                    CommandOrigin::Api {
                        client_id: "test".into(),
                    },
                )
                .await
                .unwrap();
        }
        coordinator.shutdown().await.unwrap();
        task.await.unwrap();
        persistence.flush().await.unwrap();
        assert_eq!(
            load(&directory).unwrap().presets[0]
                .as_ref()
                .and_then(|preset| preset.title.as_deref()),
            Some("latest")
        );
        fs::remove_dir_all(directory).unwrap();
    }
}
