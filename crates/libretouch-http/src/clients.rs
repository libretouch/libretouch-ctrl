//! Enrolled clients and their credentials.
//!
//! A credential is 32 random bytes, handed to the client once (as a bearer
//! token, or inside the session cookie) and stored only as its SHA-256. The
//! store is one JSON document in the state directory, replaced atomically.

use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;

const FILE_NAME: &str = "clients.json";
const SCHEMA_VERSION: u32 = 1;
/// At most this many enrolled clients.
pub const MAX_CLIENTS: usize = 32;
pub const MAX_NAME_BYTES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    App,
    Browser,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientRecord {
    pub id: String,
    pub name: String,
    pub kind: ClientKind,
    pub token_hash: String,
    pub created_unix: u64,
    pub last_used_unix: Option<u64>,
}

impl std::fmt::Debug for ClientRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ClientRecord")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema_version: u32,
    clients: Vec<ClientRecord>,
}

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("client store I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("client store is malformed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("client store has schema {0}, newer than this program understands")]
    FutureSchema(u32),
    #[error("too many enrolled clients")]
    Full,
}

/// A newly issued credential: shown to its client exactly once.
#[derive(Debug)]
pub struct Issued {
    pub client_id: String,
    pub token: String,
}

#[derive(Debug, Clone)]
pub struct ClientStore {
    path: PathBuf,
    clients: Arc<Mutex<Vec<ClientRecord>>>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn hash(token: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token))
}

fn random_id(bytes: usize) -> String {
    let mut buffer = vec![0_u8; bytes];
    rand::fill(buffer.as_mut_slice());
    URL_SAFE_NO_PAD.encode(buffer)
}

impl ClientStore {
    /// Open the store in `state_dir`. When it does not exist yet, the clients
    /// libretouch-ctrl enrolled (in `legacy_state`, its `state.json`) are
    /// taken over, so they keep working.
    pub fn open(state_dir: &Path, legacy_state: Option<&Path>) -> Result<Self, StoreError> {
        let path = state_dir.join(FILE_NAME);
        let clients = match fs::read(&path) {
            Ok(bytes) => {
                let document: Document = serde_json::from_slice(&bytes)?;
                if document.schema_version > SCHEMA_VERSION {
                    return Err(StoreError::FutureSchema(document.schema_version));
                }
                document.clients
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let migrated = legacy_state.map(migrate).unwrap_or_default();
                if !migrated.is_empty() {
                    tracing::info!(clients = migrated.len(), "took over enrolled clients");
                }
                migrated
            }
            Err(error) => return Err(error.into()),
        };
        let store = Self {
            path,
            clients: Arc::new(Mutex::new(clients)),
        };
        store.save()?;
        Ok(store)
    }

    fn save(&self) -> Result<(), StoreError> {
        let document = Document {
            schema_version: SCHEMA_VERSION,
            clients: self.clients.lock().expect("client lock poisoned").clone(),
        };
        let bytes = serde_json::to_vec_pretty(&document)?;
        let temporary = self.path.with_extension("tmp");
        let _ = fs::remove_file(&temporary);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, &self.path)?;
        if let Some(parent) = self.path.parent() {
            fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    }

    /// Enroll a client and return its credential.
    pub fn issue(&self, name: &str, kind: ClientKind) -> Result<Issued, StoreError> {
        let mut token = [0_u8; 32];
        rand::fill(&mut token);
        let record = ClientRecord {
            id: random_id(16),
            name: name.to_owned(),
            kind,
            token_hash: hash(&token),
            created_unix: now(),
            last_used_unix: None,
        };
        let client_id = record.id.clone();
        {
            let mut clients = self.clients.lock().expect("client lock poisoned");
            if clients.len() >= MAX_CLIENTS {
                return Err(StoreError::Full);
            }
            clients.push(record);
        }
        if let Err(error) = self.save() {
            self.clients
                .lock()
                .expect("client lock poisoned")
                .retain(|client| client.id != client_id);
            return Err(error);
        }
        Ok(Issued {
            client_id,
            token: URL_SAFE_NO_PAD.encode(token),
        })
    }

    /// The client a credential belongs to. Compares in constant time and
    /// records the use (in memory; it reaches the disk with the next write).
    pub fn authenticate(&self, token: &str) -> Option<String> {
        if token.len() > 128 {
            return None;
        }
        let token = URL_SAFE_NO_PAD.decode(token).ok()?;
        let candidate = Sha256::digest(&token);
        let mut clients = self.clients.lock().expect("client lock poisoned");
        let mut found = None;
        for client in clients.iter_mut() {
            let matches = URL_SAFE_NO_PAD
                .decode(&client.token_hash)
                .is_ok_and(|stored| {
                    stored.len() == candidate.len()
                        && bool::from(stored.as_slice().ct_eq(candidate.as_slice()))
                });
            if matches && found.is_none() {
                client.last_used_unix = Some(now());
                found = Some(client.id.clone());
            }
        }
        found
    }

    #[must_use]
    pub fn list(&self) -> Vec<ClientRecord> {
        self.clients.lock().expect("client lock poisoned").clone()
    }

    #[must_use]
    pub fn count(&self) -> usize {
        self.clients.lock().expect("client lock poisoned").len()
    }

    /// Revoke a client. `Ok(false)` when there was no such client.
    pub fn revoke(&self, id: &str) -> Result<bool, StoreError> {
        let removed = {
            let mut clients = self.clients.lock().expect("client lock poisoned");
            let before = clients.len();
            clients.retain(|client| client.id != id);
            clients.len() != before
        };
        if removed {
            self.save()?;
        }
        Ok(removed)
    }
}

/// libretouch-ctrl's `state.json` kept its clients as `api_clients`.
#[derive(Deserialize)]
struct LegacyDocument {
    #[serde(default)]
    api_clients: Vec<LegacyClient>,
}

#[derive(Deserialize)]
struct LegacyClient {
    id: String,
    name: String,
    token_hash: String,
    created_at_unix_seconds: u64,
    last_used_at_unix_seconds: Option<u64>,
    revoked: bool,
}

fn migrate(path: &Path) -> Vec<ClientRecord> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let Ok(document) = serde_json::from_slice::<LegacyDocument>(&bytes) else {
        tracing::warn!(path = %path.display(), "could not read clients to take over");
        return Vec::new();
    };
    document
        .api_clients
        .into_iter()
        .filter(|client| !client.revoked)
        .take(MAX_CLIENTS)
        .map(|client| ClientRecord {
            id: client.id,
            name: client.name,
            kind: ClientKind::App,
            token_hash: client.token_hash,
            created_unix: client.created_at_unix_seconds,
            last_used_unix: client.last_used_at_unix_seconds,
        })
        .collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "libretouch-http-{name}-{}-{}",
            std::process::id(),
            random_id(4)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn an_issued_credential_authenticates_and_survives_a_restart() {
        let dir = scratch("issue");
        let store = ClientStore::open(&dir, None).unwrap();
        let issued = store.issue("Phone", ClientKind::App).unwrap();
        assert_eq!(
            store.authenticate(&issued.token),
            Some(issued.client_id.clone())
        );
        assert_eq!(store.authenticate("nonsense"), None);
        let reopened = ClientStore::open(&dir, None).unwrap();
        assert_eq!(reopened.authenticate(&issued.token), Some(issued.client_id));
        let stored = fs::read_to_string(dir.join(FILE_NAME)).unwrap();
        assert!(!stored.contains(&issued.token), "only the hash is stored");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_revoked_client_no_longer_authenticates() {
        let dir = scratch("revoke");
        let store = ClientStore::open(&dir, None).unwrap();
        let issued = store.issue("Laptop", ClientKind::Browser).unwrap();
        assert!(store.revoke(&issued.client_id).unwrap());
        assert!(!store.revoke(&issued.client_id).unwrap());
        assert_eq!(store.authenticate(&issued.token), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_store_is_bounded() {
        let dir = scratch("full");
        let store = ClientStore::open(&dir, None).unwrap();
        for i in 0..MAX_CLIENTS {
            store.issue(&format!("c{i}"), ClientKind::App).unwrap();
        }
        assert!(matches!(
            store.issue("one more", ClientKind::App),
            Err(StoreError::Full)
        ));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn clients_of_the_old_api_are_taken_over_once_without_revoked_ones() {
        let dir = scratch("migrate");
        let legacy = dir.join("state.json");
        let token = [7_u8; 32];
        fs::write(
            &legacy,
            serde_json::json!({
                "schema_version": 1,
                "presets": [null, null, null, null, null, null],
                "api_clients": [
                    { "id": "a", "name": "Old phone", "token_hash": hash(&token),
                      "created_at_unix_seconds": 1, "last_used_at_unix_seconds": null,
                      "revoked": false },
                    { "id": "b", "name": "Gone", "token_hash": hash(&[1_u8; 32]),
                      "created_at_unix_seconds": 1, "last_used_at_unix_seconds": null,
                      "revoked": true }
                ]
            })
            .to_string(),
        )
        .unwrap();
        let store = ClientStore::open(&dir, Some(&legacy)).unwrap();
        assert_eq!(store.count(), 1);
        assert_eq!(
            store.authenticate(&URL_SAFE_NO_PAD.encode(token)),
            Some("a".into())
        );
        store.revoke("a").unwrap();
        // The store exists now: the old clients are not taken over again.
        let reopened = ClientStore::open(&dir, Some(&legacy)).unwrap();
        assert_eq!(reopened.count(), 0);
        fs::remove_dir_all(dir).unwrap();
    }
}
