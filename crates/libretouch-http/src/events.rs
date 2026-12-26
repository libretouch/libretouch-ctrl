//! `GET /api/v1/events`: Server-Sent Events, one per changed resource.
//!
//! Each event is named after its resource and carries the resource's full
//! representation, exactly what `GET` on it returns. A new stream first gets
//! every resource once, so a client needs no separate initial fetch. Changes
//! come from the daemons' change notifications; nothing here polls.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::Stream;
use serde_json::Value;
use tokio::sync::{Notify, broadcast};

use crate::ports::{Device, Player};

/// Every resource the stream carries, in the order a new stream gets them.
pub const RESOURCES: [&str; 10] = [
    "device",
    "power",
    "night",
    "playback",
    "volume",
    "sound",
    "sources",
    "presets",
    "bluetooth",
    "wifi",
];

/// How often an otherwise silent stream carries a `ping`. An event rather than
/// a comment: browsers do not show comments to the page, which could then not
/// tell a quiet device from a dead connection.
const PING_INTERVAL: Duration = Duration::from_secs(15);

/// At most this many open event streams.
pub const MAX_STREAMS: usize = 8;

/// Read one resource's current representation; `None` if its daemon is not
/// reachable right now.
pub async fn read(name: &str, device: &dyn Device, player: &dyn Player) -> Option<Value> {
    let value = match name {
        "device" => serde_json::to_value(device.device().await.ok()?),
        "power" => serde_json::to_value(device.power().await.ok()?),
        "night" => serde_json::to_value(device.night().await.ok()?),
        "presets" => serde_json::to_value(crate::ports::presets(device, player).await.ok()?),
        "bluetooth" => serde_json::to_value(device.bluetooth().await.ok()?),
        "wifi" => serde_json::to_value(device.wifi().await.ok()?),
        "playback" => serde_json::to_value(player.playback().await.ok()?),
        "volume" => serde_json::to_value(player.volume().await.ok()?),
        "sound" => serde_json::to_value(player.sound().await.ok()?),
        "sources" => serde_json::to_value(player.sources().await.ok()?),
        _ => return None,
    };
    value.ok()
}

/// Admits a limited number of streams; when they are all taken the oldest
/// ends, so a phone that reconnects is never locked out by its own stale
/// stream.
/// The open streams, oldest first, each with what ends it.
type OpenStreams = Arc<Mutex<VecDeque<(u64, Arc<Notify>)>>>;

#[derive(Debug, Clone, Default)]
pub struct Streams {
    open: OpenStreams,
    next: Arc<AtomicU64>,
}

/// Holds a stream's place; dropping it frees the place.
struct Admission {
    id: u64,
    end: Arc<Notify>,
    open: OpenStreams,
}

impl Drop for Admission {
    fn drop(&mut self) {
        self.open
            .lock()
            .expect("stream list poisoned")
            .retain(|(id, _)| *id != self.id);
    }
}

impl Streams {
    fn admit(&self) -> Admission {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let end = Arc::new(Notify::new());
        let mut open = self.open.lock().expect("stream list poisoned");
        while open.len() >= MAX_STREAMS {
            if let Some((_, oldest)) = open.pop_front() {
                oldest.notify_one();
            }
        }
        open.push_back((id, Arc::clone(&end)));
        Admission {
            id,
            end,
            open: Arc::clone(&self.open),
        }
    }

    #[cfg(test)]
    pub fn open(&self) -> usize {
        self.open.lock().expect("stream list poisoned").len()
    }
}

struct StreamState {
    device: Arc<dyn Device>,
    player: Arc<dyn Player>,
    initial: std::vec::IntoIter<&'static str>,
    device_changes: broadcast::Receiver<&'static str>,
    player_changes: broadcast::Receiver<&'static str>,
    admission: Admission,
}

enum Next {
    Resource(&'static str),
    /// Changes were dropped: resend everything.
    Lagged,
    End,
}

impl StreamState {
    async fn next(&mut self) -> Next {
        if let Some(name) = self.initial.next() {
            return Next::Resource(name);
        }
        tokio::select! {
            change = self.device_changes.recv() => match change {
                Ok(name) => Next::Resource(name),
                Err(broadcast::error::RecvError::Lagged(_)) => Next::Lagged,
                Err(broadcast::error::RecvError::Closed) => Next::End,
            },
            change = self.player_changes.recv() => match change {
                Ok(name) => Next::Resource(name),
                Err(broadcast::error::RecvError::Lagged(_)) => Next::Lagged,
                Err(broadcast::error::RecvError::Closed) => Next::End,
            },
            () = self.admission.end.notified() => Next::End,
        }
    }
}

/// The event stream for one client.
pub fn stream(
    streams: &Streams,
    device: Arc<dyn Device>,
    player: Arc<dyn Player>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>> + use<>> {
    let state = StreamState {
        device_changes: device.changes(),
        player_changes: player.changes(),
        initial: RESOURCES.to_vec().into_iter(),
        device,
        player,
        admission: streams.admit(),
    };
    let stream = futures_util::stream::unfold(state, |mut state| async move {
        loop {
            let name = match state.next().await {
                Next::Resource(name) => name,
                Next::Lagged => {
                    state.initial = RESOURCES.to_vec().into_iter();
                    continue;
                }
                Next::End => return None,
            };
            if let Some(value) = read(name, &*state.device, &*state.player).await {
                let event = Event::default().event(name).data(value.to_string());
                return Some((Ok(event), state));
            }
        }
    });
    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(PING_INTERVAL)
            .event(Event::default().event("ping").data("{}")),
    )
}
