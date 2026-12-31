//! The direct connection to a client, for pictures that move.
//!
//! Over D-Bus every frame passes through the broker, and one that arrives late
//! is shown late. Here frames come straight from the client and ahead of time,
//! each with the moment it is due, so only this server's own punctuality
//! counts.
//!
//! The connection is a pair of datagram sockets, so a message is always whole.
//! It starts with a `u64` in the machine's byte order: the time of
//! `CLOCK_MONOTONIC`, in nanoseconds, at which it is due. The frame follows, as
//! `Present` takes it; without one the panel goes dark. A message due at 0 is
//! for now, and replaces everything that is still waiting.

use std::collections::VecDeque;
use std::io;
use std::time::{Duration, Instant};

use rustix::time::{ClockId, clock_gettime};
use tokio::net::UnixDatagram;

use crate::frame::{GREY4_FRAME_BYTES, Grey4Frame};

const TIME_BYTES: usize = 8;
const MESSAGE_BYTES: usize = TIME_BYTES + GREY4_FRAME_BYTES;
/// More than a client has reason to send ahead.
const MAX_WAITING: usize = 32;

/// A frame, or `None` for a dark panel.
pub type Picture = Option<Grey4Frame>;

#[derive(Debug, Default)]
struct Queue {
    waiting: VecDeque<(Instant, Picture)>,
}

impl Queue {
    fn next_due(&self) -> Option<Instant> {
        self.waiting.front().map(|(due, _)| *due)
    }

    /// The newest picture that is due, and how many before it were missed.
    fn take_due(&mut self, now: Instant) -> Option<(Instant, Picture, usize)> {
        let due = self.waiting.partition_point(|(due, _)| *due <= now);
        let (at, picture) = self.waiting.drain(..due).next_back()?;
        Some((at, picture, due - 1))
    }

    fn add(&mut self, due: Instant, picture: Picture) -> io::Result<()> {
        if self.waiting.len() >= MAX_WAITING {
            return Err(io::Error::other("too many frames sent ahead"));
        }
        if self.waiting.back().is_some_and(|(last, _)| *last > due) {
            return Err(io::Error::other("frames sent out of order"));
        }
        self.waiting.push_back((due, picture));
        Ok(())
    }
}

fn monotonic() -> Duration {
    let now = clock_gettime(ClockId::Monotonic);
    Duration::new(
        now.tv_sec.try_into().unwrap_or_default(),
        now.tv_nsec.try_into().unwrap_or_default(),
    )
}

/// When a message is due, `None` for now, and what it shows.
fn decode(message: &[u8]) -> io::Result<(Option<Instant>, Picture)> {
    let invalid = |()| io::Error::other(format!("a message of {} bytes", message.len()));
    let (time, frame) = message
        .split_first_chunk::<TIME_BYTES>()
        .ok_or(())
        .map_err(invalid)?;
    let picture = if frame.is_empty() {
        None
    } else {
        Some(
            Grey4Frame::from_wire(frame.to_vec())
                .map_err(|_| ())
                .map_err(invalid)?,
        )
    };
    let due = match u64::from_ne_bytes(*time) {
        0 => None,
        due => {
            let ahead = Duration::from_nanos(due).saturating_sub(monotonic());
            Some(Instant::now() + ahead)
        }
    };
    Ok((due, picture))
}

/// Put a client's pictures up when they are due. Returns when the client
/// breaks the protocol; otherwise this runs until it is aborted.
pub async fn run<F: Future<Output = ()>>(
    socket: UnixDatagram,
    mut put: impl FnMut(Picture) -> F,
) -> io::Error {
    let mut queue = Queue::default();
    // One more than fits, so that a longer message is noticed.
    let mut buffer = vec![0; MESSAGE_BYTES + 1];
    // Of the movement under way, for the log.
    let (mut shown, mut missed, mut latest) = (0_usize, 0, Duration::ZERO);
    loop {
        let due = queue.next_due();
        let wait = async {
            match due {
                Some(due) => tokio::time::sleep_until(due.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            // What is due goes first: the messages can wait in the socket.
            biased;
            () = wait => {
                let now = Instant::now();
                if let Some((due, picture, skipped)) = queue.take_due(now) {
                    shown += 1;
                    missed += skipped;
                    latest = latest.max(now.saturating_duration_since(due));
                    put(picture).await;
                }
            }
            received = socket.recv(&mut buffer) => {
                let message = received.and_then(|length| decode(&buffer[..length]));
                let added = match message {
                    Ok((Some(due), picture)) => queue.add(due, picture),
                    Ok((None, picture)) => {
                        if shown > 0 {
                            tracing::debug!(shown, missed, ?latest, "movement over");
                            (shown, missed, latest) = (0, 0, Duration::ZERO);
                        }
                        queue.waiting.clear();
                        put(picture).await;
                        Ok(())
                    }
                    Err(error) => Err(error),
                };
                if let Err(error) = added {
                    return error;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    fn frame(level: u8) -> Grey4Frame {
        Grey4Frame::from_wire(vec![level; GREY4_FRAME_BYTES]).unwrap()
    }

    fn message(due: u64, level: u8) -> Vec<u8> {
        [&due.to_ne_bytes()[..], frame(level).as_wire()].concat()
    }

    fn due_in(milliseconds: u64) -> u64 {
        let due = monotonic() + Duration::from_millis(milliseconds);
        due.as_nanos().try_into().unwrap()
    }

    type Shown = Arc<Mutex<Vec<(Duration, Picture)>>>;

    fn start() -> (UnixDatagram, Shown, tokio::task::JoinHandle<io::Error>) {
        let (client, server) = UnixDatagram::pair().unwrap();
        let shown = Shown::default();
        let record = Arc::clone(&shown);
        let started = Instant::now();
        let task = tokio::spawn(async move {
            run(server, |picture| {
                record.lock().unwrap().push((started.elapsed(), picture));
                std::future::ready(())
            })
            .await
        });
        (client, shown, task)
    }

    #[tokio::test]
    async fn frames_wait_until_they_are_due() {
        let (client, shown, task) = start();
        for (after, level) in [(60, 1), (120, 2)] {
            client.send(&message(due_in(after), level)).await.unwrap();
        }
        client.send(&message(due_in(180), 3)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let shown = shown.lock().unwrap();
        assert_eq!(
            shown
                .iter()
                .map(|(_, picture)| picture.clone())
                .collect::<Vec<_>>(),
            [1, 2, 3].map(|level| Some(frame(level)))
        );
        for ((at, _), due) in shown.iter().zip([60, 120, 180]) {
            assert!(*at >= Duration::from_millis(due - 5), "{at:?} for {due}");
        }
        task.abort();
    }

    #[tokio::test]
    async fn a_picture_for_now_replaces_the_waiting_ones() {
        let (client, shown, task) = start();
        client.send(&message(due_in(50), 1)).await.unwrap();
        client.send(&message(0, 2)).await.unwrap();
        client.send(&0_u64.to_ne_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let shown: Vec<_> = shown.lock().unwrap().iter().map(|s| s.1.clone()).collect();
        assert_eq!(shown, [Some(frame(2)), None]);
        task.abort();
    }

    #[tokio::test]
    async fn a_client_that_breaks_the_protocol_is_dropped() {
        for wrong in [vec![0; 3], vec![0; MESSAGE_BYTES - 1], vec![0; 9000]] {
            let (client, _, task) = start();
            client.send(&wrong).await.unwrap();
            task.await.unwrap();
        }
        let (client, shown, task) = start();
        for _ in 0..=MAX_WAITING {
            // The last ones fail if it has been dropped already.
            let _ = client.send(&message(due_in(5000), 1)).await;
        }
        task.await.unwrap();
        assert!(shown.lock().unwrap().is_empty());
    }

    #[test]
    fn late_pictures_are_skipped_for_the_newest() {
        let start = Instant::now();
        let at = |milliseconds| start + Duration::from_millis(milliseconds);
        let mut queue = Queue::default();
        for step in 1..=4_u8 {
            queue
                .add(at(u64::from(step) * 35), Some(frame(step)))
                .unwrap();
        }
        assert!(queue.take_due(at(34)).is_none());
        assert_eq!(queue.take_due(at(110)), Some((at(105), Some(frame(3)), 2)));
        assert_eq!(queue.next_due(), Some(at(140)));
        assert!(queue.add(at(100), None).is_err());
    }
}
