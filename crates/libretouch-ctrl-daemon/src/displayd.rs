//! `DisplayPort` backed by libretouch-displayd instead of DRM directly.
//!
//! libretouch-ctrl used to open `/dev/dri/card0` itself. That does not work on
//! a device where anything else also wants the panel: DRM master is exclusive,
//! so the boot animation held it while this daemon was starting (EACCES on
//! atomic modeset), and released it by disabling the connector on its way out
//! (EINVAL on every present afterwards, permanently). Ownership now sits in
//! one process for the lifetime of the system and this is a client of it.
//!
//! Only the transport changed. The views, how they are drawn
//! and the splash all still live here, because the server deliberately knows
//! nothing about what a "pairing screen" looks like.

use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rustix::time::{ClockId, clock_gettime};
use tokio::net::UnixDatagram;
use zbus::Connection;

use crate::display::{DisplayError, DisplayPort, Frame};

const BUS_NAME: &str = "org.libretouch.Display";
const OBJECT_PATH: &str = "/org/libretouch/Display";
const INTERFACE: &str = "org.libretouch.Display1";

#[zbus::proxy(
    interface = "org.libretouch.Display1",
    default_service = "org.libretouch.Display",
    default_path = "/org/libretouch/Display"
)]
trait Display {
    /// The direct connection that frames are sent over.
    fn connect(&self) -> zbus::Result<zbus::OwnedFd>;
    #[zbus(property)]
    fn set_brightness(&self, percent: u32) -> zbus::Result<()>;
}

/// The bus connection is kept with the link: the server ties the panel to it,
/// and turns the panel off when it goes.
#[derive(Debug)]
struct Link {
    proxy: DisplayProxy<'static>,
    socket: UnixDatagram,
    /// What was set over this link.
    brightness: Option<u8>,
}

#[derive(Debug, Default)]
pub struct DisplaydPort {
    link: Option<Link>,
}

impl DisplaydPort {
    #[must_use]
    pub const fn new() -> Self {
        Self { link: None }
    }

    /// Connect lazily and keep the connection.
    ///
    /// Lazily because the server may still be starting when this daemon is:
    /// both are ordinary system services and systemd only orders their
    /// *starts*. A failure here is reported as a normal display error, so the
    /// existing reconnect-with-backoff in the display worker handles it
    /// rather than a second retry loop being invented.
    async fn link(&mut self) -> Result<&mut Link, DisplayError> {
        if self.link.is_none() {
            let bus = Connection::system().await.map_err(|error| {
                DisplayError::Unavailable(format!("connect to the system bus: {error}"))
            })?;
            let reach = |error: zbus::Error| {
                DisplayError::Unavailable(format!("reach {BUS_NAME} at {OBJECT_PATH}: {error}"))
            };
            let proxy = DisplayProxy::new(&bus).await.map_err(reach)?;
            let socket = proxy.connect().await.map_err(reach)?;
            let socket = into_socket(socket.into()).map_err(|error| {
                DisplayError::Unavailable(format!("use the display server's socket: {error}"))
            })?;
            tracing::info!(
                bus = BUS_NAME,
                interface = INTERFACE,
                "display server reached"
            );
            self.link = Some(Link {
                proxy,
                socket,
                brightness: None,
            });
        }
        Ok(self.link.as_mut().expect("link was just set"))
    }

    async fn send(&mut self, message: &[u8]) -> Result<(), DisplayError> {
        let result = self.link().await?.socket.send(message).await;
        if let Err(error) = result {
            // Most likely the server restarted and this is a dead connection.
            self.link = None;
            return Err(DisplayError::Unavailable(format!("send a frame: {error}")));
        }
        Ok(())
    }
}

fn into_socket(socket: OwnedFd) -> std::io::Result<UnixDatagram> {
    let socket = std::os::unix::net::UnixDatagram::from(socket);
    socket.set_nonblocking(true)?;
    UnixDatagram::from_std(socket)
}

/// When a frame is due, as the server wants it: nanoseconds of the clock both
/// programs share, and 0 for now.
fn due(at: Option<Instant>) -> [u8; 8] {
    let due = at.map_or(0, |at| {
        let now = clock_gettime(ClockId::Monotonic);
        let now = Duration::new(
            now.tv_sec.try_into().unwrap_or_default(),
            now.tv_nsec.try_into().unwrap_or_default(),
        );
        let due = now + at.saturating_duration_since(Instant::now());
        due.as_nanos().try_into().unwrap_or(u64::MAX)
    });
    due.to_ne_bytes()
}

#[async_trait]
impl DisplayPort for DisplaydPort {
    async fn show(&mut self, frame: Frame, at: Option<Instant>) -> Result<(), DisplayError> {
        self.send(&[&due(at)[..], frame.bytes()].concat()).await
    }

    async fn blank(&mut self) -> Result<(), DisplayError> {
        self.send(&due(None)).await
    }

    async fn set_brightness(&mut self, percent: u8) {
        // Without a link the frame that follows reports it, and is tried
        // again together with this.
        let Ok(link) = self.link().await else { return };
        if link.brightness == Some(percent) {
            return;
        }
        link.brightness = Some(percent);
        if let Err(error) = link.proxy.set_brightness(percent.into()).await {
            tracing::warn!(percent, %error, "the display's brightness could not be set");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_due_time_is_on_the_shared_clock() {
        let clock = || {
            let now = clock_gettime(ClockId::Monotonic);
            now.tv_sec.cast_unsigned() * 1_000_000_000 + now.tv_nsec.cast_unsigned()
        };
        assert_eq!(due(None), [0; 8]);
        let ahead = Duration::from_millis(100);
        let before = clock();
        let due = u64::from_ne_bytes(due(Some(Instant::now() + ahead)));
        assert!(due >= before + 99_000_000 && due <= clock() + 100_000_000);
    }

    #[tokio::test]
    async fn a_closed_connection_is_an_error() {
        let (ours, theirs) = UnixDatagram::pair().unwrap();
        ours.send(&[0; 6152]).await.unwrap();
        drop(theirs);
        assert!(ours.send(&[0; 6152]).await.is_err());
    }
}
