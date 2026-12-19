//! `DisplayPort` backed by libretouch-displayd instead of DRM directly.
//!
//! libretouch-ctrl used to open `/dev/dri/card0` itself. That does not work on
//! a device where anything else also wants the panel: DRM master is exclusive,
//! so the boot animation held it while this daemon was starting (EACCES on
//! atomic modeset), and released it by disabling the connector on its way out
//! (EINVAL on every present afterwards, permanently). Ownership now sits in
//! one process for the lifetime of the system and this is a client of it.
//!
//! Only the transport changed. `DisplayView`, `BasicRenderer`, `view_lines`
//! and the splash all still live here, because the server deliberately knows
//! nothing about what a "pairing screen" looks like.

use async_trait::async_trait;
use zbus::Connection;

use crate::display::{DISPLAY_HEIGHT, DISPLAY_WIDTH, DisplayError, DisplayPort, Frame};

const BUS_NAME: &str = "org.libretouch.Display";
const OBJECT_PATH: &str = "/org/libretouch/Display";
const INTERFACE: &str = "org.libretouch.Display1";

/// Bytes in one 4bpp frame: two pixels per byte.
const WIRE_FRAME_BYTES: usize = (DISPLAY_WIDTH as usize * DISPLAY_HEIGHT as usize) / 2;

#[zbus::proxy(
    interface = "org.libretouch.Display1",
    default_service = "org.libretouch.Display",
    default_path = "/org/libretouch/Display"
)]
trait Display {
    fn present(&self, frame: &[u8]) -> zbus::Result<()>;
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
        let packed = pack_grey4(&frame)?;
        let result = self.proxy().await?.present(&packed).await;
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

/// Convert the renderer's XRGB8888 surface to the 4bpp wire format.
///
/// The renderer draws in `BinaryColor`, so every pixel is already 0x00 or
/// 0xFF; taking the top nibble of the blue channel therefore yields 0x0 or
/// 0xF with no dithering decision to make. Written against the channel value
/// rather than a boolean so a future greyscale renderer keeps working.
///
/// Even x goes in the high nibble, matching `DRM_FORMAT_R4` and the server's
/// documented layout.
fn pack_grey4(frame: &Frame) -> Result<Vec<u8>, DisplayError> {
    if frame.width != DISPLAY_WIDTH || frame.height != DISPLAY_HEIGHT {
        return Err(DisplayError::Unsupported(format!(
            "frame is {}x{}, panel is {DISPLAY_WIDTH}x{DISPLAY_HEIGHT}",
            frame.width, frame.height
        )));
    }
    let packed: Vec<u8> = frame
        .pixels
        .chunks_exact(8)
        .map(|two_pixels| {
            let even = two_pixels[0] >> 4;
            let odd = two_pixels[4] >> 4;
            (even << 4) | odd
        })
        .collect();
    if packed.len() != WIRE_FRAME_BYTES {
        return Err(DisplayError::Unsupported(format!(
            "packed {} bytes, expected {WIRE_FRAME_BYTES}",
            packed.len()
        )));
    }
    Ok(packed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn surface(fill: impl Fn(usize) -> u8) -> Frame {
        let count = DISPLAY_WIDTH as usize * DISPLAY_HEIGHT as usize;
        let mut pixels = Vec::with_capacity(count * 4);
        for index in 0..count {
            let value = fill(index);
            pixels.extend_from_slice(&[value, value, value, 0]);
        }
        Frame {
            width: DISPLAY_WIDTH,
            height: DISPLAY_HEIGHT,
            pixels,
        }
    }

    #[test]
    fn packed_frame_is_the_size_the_server_demands() {
        let packed = pack_grey4(&surface(|_| 0)).unwrap();
        assert_eq!(packed.len(), 6144);
    }

    #[test]
    fn even_pixel_lands_in_the_high_nibble() {
        // Mirrors the server's own test. If these two ever disagree every
        // pair of pixels is swapped, which is hard to see on a 128px panel.
        let packed = pack_grey4(&surface(|index| if index == 0 { 0xFF } else { 0x00 })).unwrap();
        assert_eq!(packed[0], 0xF0);

        let packed = pack_grey4(&surface(|index| if index == 1 { 0xFF } else { 0x00 })).unwrap();
        assert_eq!(packed[0], 0x0F);
    }

    #[test]
    fn wrong_geometry_is_refused_rather_than_truncated() {
        let mut frame = surface(|_| 0);
        frame.width = 64;
        assert!(pack_grey4(&frame).is_err());
    }
}
