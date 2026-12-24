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

use async_trait::async_trait;
use serde_bytes::Bytes;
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
    // `Bytes` goes into the message in one piece; a plain slice would be
    // written byte by byte, which is most of the cost of a frame.
    fn present(&self, frame: &Bytes) -> zbus::Result<()>;
    fn blank(&self) -> zbus::Result<()>;
}

#[derive(Debug)]
pub struct DisplaydPort {
    proxy: Option<DisplayProxy<'static>>,
}

impl DisplaydPort {
    #[must_use]
    pub const fn new() -> Self {
        Self { proxy: None }
    }

    /// Connect lazily and cache the proxy.
    ///
    /// Lazily because the server may still be starting when this daemon is:
    /// both are ordinary system services and systemd only orders their
    /// *starts*. A failure here is reported as a normal display error, so the
    /// existing reconnect-with-backoff in the display worker handles it
    /// rather than a second retry loop being invented.
    async fn proxy(&mut self) -> Result<&DisplayProxy<'static>, DisplayError> {
        if self.proxy.is_none() {
            let connection = Connection::system().await.map_err(|error| {
                DisplayError::Unavailable(format!("connect to the system bus: {error}"))
            })?;
            let proxy = DisplayProxy::new(&connection).await.map_err(|error| {
                DisplayError::Unavailable(format!("reach {BUS_NAME} at {OBJECT_PATH}: {error}"))
            })?;
            tracing::info!(
                bus = BUS_NAME,
                interface = INTERFACE,
                "display server reached"
            );
            self.proxy = Some(proxy);
        }
        Ok(self.proxy.as_ref().expect("proxy was just set"))
    }

    /// Drop the cached proxy so the next call reconnects.
    fn forget(&mut self) {
        self.proxy = None;
    }
}

impl Default for DisplaydPort {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl DisplayPort for DisplaydPort {
    async fn show(&mut self, frame: Frame) -> Result<(), DisplayError> {
        let frame = Bytes::new(frame.bytes());
        let result = self.proxy().await?.present(frame).await;
        match result {
            Ok(()) => Ok(()),
            Err(error) => {
                // Most likely the server restarted and this proxy points at a
                // dead connection.
                self.forget();
                Err(DisplayError::Unavailable(format!("present: {error}")))
            }
        }
    }

    async fn blank(&mut self) -> Result<(), DisplayError> {
        match self.proxy().await?.blank().await {
            Ok(()) => Ok(()),
            Err(error) => {
                self.forget();
                Err(DisplayError::Unavailable(format!("blank: {error}")))
            }
        }
    }
}
