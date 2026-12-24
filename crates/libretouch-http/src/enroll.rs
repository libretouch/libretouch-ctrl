//! Enrolling a client: the client asks, the person at the device confirms.
//!
//! `POST /api/v1/enrollments` creates an enrollment with a six-digit code
//! and asks libretouch-ctrl to show it; the client polls until the person at
//! the device has confirmed or rejected it, or it expired. The first poll
//! that sees it confirmed gets the new credential, exactly once.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;

use crate::clients::{ClientKind, ClientStore, Issued, MAX_CLIENTS, MAX_NAME_BYTES, StoreError};
use crate::ports::{Device, Outcome, PortError};

/// How long an enrollment can be polled after it was created.
pub const LIFETIME: Duration = Duration::from_secs(90);
/// How long the person at the device has to answer; libretouch-ctrl expires
/// its side after the same time.
pub const ANSWER_WINDOW: Duration = Duration::from_mins(1);
/// Enrollment requests per source address and minute.
const REQUESTS_PER_MINUTE: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Pending,
    Confirmed,
    Rejected,
    Expired,
}

#[derive(Debug)]
struct Enrollment {
    name: String,
    kind: ClientKind,
    created: Instant,
    state: State,
    /// Set once the credential has been handed out.
    claimed: bool,
}

/// What a poll returns.
#[derive(Debug)]
pub enum Poll {
    Pending,
    Rejected,
    Expired,
    /// Confirmed, and this poll gets the credential.
    Issued {
        issued: Issued,
        kind: ClientKind,
    },
    /// Confirmed, and the credential went to an earlier poll.
    Claimed,
}

#[derive(Debug, PartialEq, Eq)]
pub enum EnrollError {
    InvalidName,
    TooMany,
    Full,
    Busy,
    Unavailable,
    NotFound,
    Store,
}

#[derive(Debug)]
pub struct Created {
    pub id: String,
    pub code: String,
}

#[derive(Clone)]
pub struct Enrollments {
    device: Arc<dyn Device>,
    clients: ClientStore,
    inner: Arc<Mutex<Inner>>,
}

impl std::fmt::Debug for Enrollments {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Enrollments")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
struct Inner {
    enrollments: HashMap<String, Enrollment>,
    requests: HashMap<IpAddr, VecDeque<Instant>>,
}

impl Inner {
    fn purge(&mut self, now: Instant) {
        self.enrollments
            .retain(|_, enrollment| now.duration_since(enrollment.created) < LIFETIME);
        for enrollment in self.enrollments.values_mut() {
            if enrollment.state == State::Pending
                && now.duration_since(enrollment.created) >= ANSWER_WINDOW
            {
                enrollment.state = State::Expired;
            }
        }
        self.requests.retain(|_, times| {
            while times
                .front()
                .is_some_and(|time| now.duration_since(*time) >= Duration::from_mins(1))
            {
                times.pop_front();
            }
            !times.is_empty()
        });
    }
}

fn random_code() -> String {
    let value = rand::random_range(0_u32..1_000_000);
    format!("{value:06}")
}

impl Enrollments {
    /// Start listening for answers from the device.
    #[must_use]
    pub fn new(device: Arc<dyn Device>, clients: ClientStore) -> Self {
        let enrollments = Self {
            device,
            clients,
            inner: Arc::new(Mutex::new(Inner::default())),
        };
        let mut answers = enrollments.device.confirmations();
        let inner = Arc::clone(&enrollments.inner);
        tokio::spawn(async move {
            loop {
                match answers.recv().await {
                    Ok((id, outcome)) => {
                        let mut inner = inner.lock().expect("enrollment lock poisoned");
                        if let Some(enrollment) = inner.enrollments.get_mut(&id)
                            && enrollment.state == State::Pending
                        {
                            enrollment.state = match outcome {
                                Outcome::Confirmed => State::Confirmed,
                                Outcome::Rejected => State::Rejected,
                                Outcome::Expired => State::Expired,
                            };
                            tracing::info!(state = ?enrollment.state, "enrollment answered");
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        enrollments
    }

    pub async fn create(
        &self,
        name: &str,
        kind: ClientKind,
        peer: IpAddr,
    ) -> Result<Created, EnrollError> {
        let name = name.trim();
        if name.is_empty() || name.len() > MAX_NAME_BYTES || name.chars().any(char::is_control) {
            return Err(EnrollError::InvalidName);
        }
        if self.clients.count() >= MAX_CLIENTS {
            return Err(EnrollError::Full);
        }
        let mut id_bytes = [0_u8; 16];
        rand::fill(&mut id_bytes);
        let id = URL_SAFE_NO_PAD.encode(id_bytes);
        let code = random_code();
        {
            let now = Instant::now();
            let mut inner = self.inner.lock().expect("enrollment lock poisoned");
            inner.purge(now);
            let times = inner.requests.entry(peer).or_default();
            if times.len() >= REQUESTS_PER_MINUTE {
                return Err(EnrollError::TooMany);
            }
            times.push_back(now);
            if inner
                .enrollments
                .values()
                .any(|enrollment| enrollment.state == State::Pending)
            {
                return Err(EnrollError::Busy);
            }
            inner.enrollments.insert(
                id.clone(),
                Enrollment {
                    name: name.to_owned(),
                    kind,
                    created: now,
                    state: State::Pending,
                    claimed: false,
                },
            );
        }
        if let Err(error) = self.device.request_confirmation(&id, name, &code).await {
            self.inner
                .lock()
                .expect("enrollment lock poisoned")
                .enrollments
                .remove(&id);
            return Err(match error {
                PortError::Busy => EnrollError::Busy,
                _ => EnrollError::Unavailable,
            });
        }
        tracing::info!(?kind, "enrollment requested");
        Ok(Created { id, code })
    }

    pub fn poll(&self, id: &str) -> Result<Poll, EnrollError> {
        let (name, kind) = {
            let mut inner = self.inner.lock().expect("enrollment lock poisoned");
            inner.purge(Instant::now());
            let enrollment = inner.enrollments.get_mut(id).ok_or(EnrollError::NotFound)?;
            match enrollment.state {
                State::Pending => return Ok(Poll::Pending),
                State::Rejected => return Ok(Poll::Rejected),
                State::Expired => return Ok(Poll::Expired),
                State::Confirmed if enrollment.claimed => return Ok(Poll::Claimed),
                State::Confirmed => {
                    enrollment.claimed = true;
                    (enrollment.name.clone(), enrollment.kind)
                }
            }
        };
        match self.clients.issue(&name, kind) {
            Ok(issued) => {
                tracing::info!(client = %issued.client_id, ?kind, "client enrolled");
                Ok(Poll::Issued { issued, kind })
            }
            Err(error) => {
                tracing::error!(%error, "could not store an enrolled client");
                if let Some(enrollment) = self
                    .inner
                    .lock()
                    .expect("enrollment lock poisoned")
                    .enrollments
                    .get_mut(id)
                {
                    enrollment.claimed = false;
                }
                Err(match error {
                    StoreError::Full => EnrollError::Full,
                    _ => EnrollError::Store,
                })
            }
        }
    }

    pub async fn cancel(&self, id: &str) -> Result<(), EnrollError> {
        let pending = {
            let mut inner = self.inner.lock().expect("enrollment lock poisoned");
            let enrollment = inner.enrollments.remove(id).ok_or(EnrollError::NotFound)?;
            enrollment.state == State::Pending
        };
        if pending {
            let _ = self.device.cancel_confirmation(id).await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crate::clients::tests::scratch;
    use crate::ports::fake::FakeDevice;

    const PEER: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    async fn settle() {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    }

    fn setup(name: &str) -> (Arc<FakeDevice>, Enrollments, ClientStore) {
        let device = Arc::new(FakeDevice::default());
        let clients = ClientStore::open(&scratch(name), None).unwrap();
        let enrollments = Enrollments::new(device.clone(), clients.clone());
        (device, enrollments, clients)
    }

    #[tokio::test]
    async fn a_confirmed_enrollment_issues_its_credential_exactly_once() {
        let (device, enrollments, clients) = setup("enroll-ok");
        let created = enrollments
            .create("  Phone ", ClientKind::App, PEER)
            .await
            .unwrap();
        assert_eq!(created.code.len(), 6);
        let requested = device.requested.lock().unwrap().clone();
        assert_eq!(
            requested,
            vec![(created.id.clone(), "Phone".into(), created.code.clone())]
        );
        assert!(matches!(enrollments.poll(&created.id), Ok(Poll::Pending)));

        device.answer(Outcome::Confirmed);
        settle().await;
        let Ok(Poll::Issued { issued, kind }) = enrollments.poll(&created.id) else {
            panic!("expected the credential");
        };
        assert_eq!(kind, ClientKind::App);
        assert_eq!(clients.authenticate(&issued.token), Some(issued.client_id));
        assert!(matches!(enrollments.poll(&created.id), Ok(Poll::Claimed)));
    }

    #[tokio::test]
    async fn a_rejected_enrollment_issues_nothing() {
        let (device, enrollments, clients) = setup("enroll-no");
        let created = enrollments
            .create("Laptop", ClientKind::Browser, PEER)
            .await
            .unwrap();
        device.answer(Outcome::Rejected);
        settle().await;
        assert!(matches!(enrollments.poll(&created.id), Ok(Poll::Rejected)));
        assert_eq!(clients.count(), 0);
    }

    #[tokio::test]
    async fn one_at_a_time_and_names_are_checked() {
        let (_device, enrollments, _) = setup("enroll-busy");
        enrollments
            .create("Phone", ClientKind::App, PEER)
            .await
            .unwrap();
        assert_eq!(
            enrollments
                .create("Other", ClientKind::App, PEER)
                .await
                .unwrap_err(),
            EnrollError::Busy
        );
        assert_eq!(
            enrollments
                .create("   ", ClientKind::App, PEER)
                .await
                .unwrap_err(),
            EnrollError::InvalidName
        );
        assert_eq!(
            enrollments.poll("unknown").unwrap_err(),
            EnrollError::NotFound
        );
    }

    #[tokio::test]
    async fn requests_are_rate_limited_per_address() {
        let (_device, enrollments, _) = setup("enroll-rate");
        for _ in 0..REQUESTS_PER_MINUTE {
            // Busy after the first, but every attempt counts.
            let _ = enrollments.create("Phone", ClientKind::App, PEER).await;
        }
        assert_eq!(
            enrollments
                .create("Phone", ClientKind::App, PEER)
                .await
                .unwrap_err(),
            EnrollError::TooMany
        );
    }

    #[tokio::test]
    async fn cancelling_withdraws_the_request_at_the_device() {
        let (device, enrollments, _) = setup("enroll-cancel");
        let created = enrollments
            .create("Phone", ClientKind::App, PEER)
            .await
            .unwrap();
        enrollments.cancel(&created.id).await.unwrap();
        assert_eq!(
            device.cancelled.lock().unwrap().clone(),
            vec![created.id.clone()]
        );
        assert_eq!(
            enrollments.poll(&created.id).unwrap_err(),
            EnrollError::NotFound
        );
        // and a new request is possible again
        enrollments
            .create("Phone", ClientKind::App, PEER)
            .await
            .unwrap();
    }
}
