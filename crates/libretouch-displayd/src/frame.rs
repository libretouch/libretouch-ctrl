//! The frame format carried over D-Bus, and its conversion to what DRM wants.
//!
//! # Why 4bpp on the wire
//!
//! The panel is an SSD1327: 128x96, four bits of greyscale per pixel, two
//! pixels to a byte. That is 6144 bytes per frame. Describing the wire format
//! as anything else means every client pays to produce pixels the hardware
//! cannot show -- XRGB8888 would be 49152 bytes, 8x the traffic, to carry the
//! same information.
//!
//! The packing deliberately matches `DRM_FORMAT_R4`, which the kernel UAPI
//! documents as `[7:0] R0:R1 4:4 two pixels/byte`: the **even** x pixel is in
//! the **high** nibble. That is also the SSD1327's own layout.
//!
//! # Why we still hand DRM XRGB8888
//!
//! `ssd130x_formats[]` in the driver advertises exactly one plane format,
//! `DRM_FORMAT_XRGB8888`, so that is what a framebuffer has to be today --
//! even though the driver immediately converts it back down (XRGB8888 ->
//! RGB332 -> R8 -> packed 4bpp) to reach the panel.
//!
//! Because the wire format is already R4-shaped, that conversion is confined
//! to [`Grey4Frame::to_xrgb8888`] below. Teaching the driver to accept R4
//! directly -- the format exists, and the driver's internal pipeline already
//! ends at packed 4bpp -- would delete that one function and change nothing
//! else. No client, and no part of the D-Bus contract, would notice.

use std::ops::Range;

pub const DISPLAY_WIDTH: u32 = 128;
pub const DISPLAY_HEIGHT: u32 = 96;

/// Bits per pixel on the wire. Reported over D-Bus so clients do not hardcode it.
pub const WIRE_BITS_PER_PIXEL: u32 = 4;

/// Bytes in one wire frame: two pixels per byte.
pub const GREY4_FRAME_BYTES: usize = (DISPLAY_WIDTH as usize * DISPLAY_HEIGHT as usize) / 2;

/// Bytes in one row of a wire frame.
const ROW_BYTES: usize = DISPLAY_WIDTH as usize / 2;

/// One frame of 4bpp greyscale, exactly as it arrives over D-Bus.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Grey4Frame {
    packed: Vec<u8>,
}

impl Grey4Frame {
    /// Wrap wire bytes, rejecting anything that is not exactly one frame.
    ///
    /// Length is the only validation possible: every byte value is a legal
    /// pair of greyscale levels, so a wrong-sized buffer is the sole way a
    /// client can be detectably wrong.
    pub fn from_wire(packed: Vec<u8>) -> Result<Self, FrameError> {
        if packed.len() != GREY4_FRAME_BYTES {
            return Err(FrameError::WrongLength {
                got: packed.len(),
                want: GREY4_FRAME_BYTES,
            });
        }
        Ok(Self { packed })
    }

    /// An all-black frame. Used by tests, and kept because clearing before
    /// a disable is the obvious next thing anyone will want.
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn black() -> Self {
        Self {
            packed: vec![0; GREY4_FRAME_BYTES],
        }
    }

    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn as_wire(&self) -> &[u8] {
        &self.packed
    }

    /// The rows that differ from `shown`, the frame on the panel, if any.
    ///
    /// Everything between the first and the last one counts: the panel hangs
    /// on a slow bus, on which a whole frame takes 25 ms, but the few rows
    /// between two moving lines cost less than a second transfer.
    #[must_use]
    pub fn changed_rows(&self, shown: Option<&Self>) -> Option<Range<usize>> {
        let Some(shown) = shown else {
            return Some(0..DISPLAY_HEIGHT as usize);
        };
        let mut changed = self
            .packed
            .chunks_exact(ROW_BYTES)
            .zip(shown.packed.chunks_exact(ROW_BYTES))
            .enumerate()
            .filter(|(_, (new, old))| new != old)
            .map(|(row, _)| row);
        let first = changed.next()?;
        Some(first..changed.next_back().unwrap_or(first) + 1)
    }

    /// Expand rows to the XRGB8888 the ssd130x plane currently demands.
    ///
    /// The driver derives luminance from the RGB channels, so each 4-bit level
    /// is replicated into all three -- `0xF` becomes `0xFF`, giving a linear
    /// ramp across the sixteen levels rather than a 0..0xF0 one that would
    /// never reach white.
    ///
    /// The levels are reduced to `brightness` percent.
    #[must_use]
    pub fn to_xrgb8888(&self, rows: Range<usize>, brightness: u8) -> Vec<u8> {
        self.packed[rows.start * ROW_BYTES..rows.end * ROW_BYTES]
            .iter()
            // High nibble is the even x pixel; see DRM_FORMAT_R4 above.
            .flat_map(|byte| [byte >> 4, byte & 0x0F])
            .flat_map(|level| {
                let value = dimmed(level, brightness) * 17; // 0x0->0x00 .. 0xF->0xFF
                [value, value, value, 0]
            })
            .collect()
    }

    /// Pack an 8-bit greyscale buffer, as produced by a GIF decoder, into 4bpp.
    pub fn from_grey8(grey: &[u8]) -> Result<Self, FrameError> {
        let want = DISPLAY_WIDTH as usize * DISPLAY_HEIGHT as usize;
        if grey.len() != want {
            return Err(FrameError::WrongLength {
                got: grey.len(),
                want,
            });
        }
        let packed = grey
            .chunks_exact(2)
            .map(|pair| ((pair[0] >> 4) << 4) | (pair[1] >> 4))
            .collect();
        Ok(Self { packed })
    }
}

/// A level at `percent` of its brightness. What can be read stays visible;
/// only the faint edges of glyphs may vanish.
fn dimmed(level: u8, percent: u8) -> u8 {
    let reduced = (u16::from(level) * u16::from(percent) + 50) / 100;
    u8::try_from(reduced)
        .unwrap_or(level)
        .max(u8::from(level >= FAINT))
}

/// Levels below this may vanish when dimmed.
const FAINT: u8 = 5;

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("frame is {got} bytes, expected exactly {want}")]
    WrongLength { got: usize, want: usize },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_frame_is_six_kilobytes() {
        // 128 * 96 / 2. Stated explicitly because the D-Bus contract documents
        // this number and clients size their buffers from it.
        assert_eq!(GREY4_FRAME_BYTES, 6144);
    }

    #[test]
    fn wrong_length_is_rejected() {
        assert!(Grey4Frame::from_wire(vec![0; GREY4_FRAME_BYTES - 1]).is_err());
        assert!(Grey4Frame::from_wire(vec![0; GREY4_FRAME_BYTES + 1]).is_err());
        assert!(Grey4Frame::from_wire(vec![0; GREY4_FRAME_BYTES]).is_ok());
    }

    #[test]
    fn high_nibble_is_the_even_pixel() {
        // The DRM_FORMAT_R4 convention. Getting this backwards mirrors every
        // pair of pixels, which is subtle enough on a 128px panel to survive
        // a casual look, so it is pinned here.
        let mut packed = vec![0_u8; GREY4_FRAME_BYTES];
        packed[0] = 0xF0;
        let xrgb = Grey4Frame::from_wire(packed)
            .unwrap()
            .to_xrgb8888(0..1, 100);
        assert_eq!(&xrgb[0..4], &[0xFF, 0xFF, 0xFF, 0x00], "pixel 0 is white");
        assert_eq!(&xrgb[4..8], &[0x00, 0x00, 0x00, 0x00], "pixel 1 is black");
    }

    #[test]
    fn levels_span_the_full_range() {
        let mut packed = vec![0_u8; GREY4_FRAME_BYTES];
        packed[0] = 0x8F;
        let xrgb = Grey4Frame::from_wire(packed)
            .unwrap()
            .to_xrgb8888(0..1, 100);
        assert_eq!(xrgb[0], 0x88, "mid level replicates, not shifts");
        assert_eq!(xrgb[4], 0xFF, "max level reaches white");
    }

    #[test]
    fn dimming_keeps_what_can_be_read() {
        assert!((0..16).all(|level| dimmed(level, 100) == level));
        assert_eq!([0, 4, 9, 15].map(|level| dimmed(level, 30)), [0, 1, 3, 5]);
        assert_eq!([0, 4, 9, 15].map(|level| dimmed(level, 1)), [0, 0, 1, 1]);
    }

    #[test]
    fn only_rows_that_changed_are_sent() {
        let black = Grey4Frame::black();
        assert_eq!(black.changed_rows(None), Some(0..96));
        assert_eq!(black.changed_rows(Some(&black)), None);
        let mut packed = vec![0_u8; GREY4_FRAME_BYTES];
        packed[20 * 64 + 63] = 1;
        let one = Grey4Frame::from_wire(packed.clone()).unwrap();
        assert_eq!(one.changed_rows(Some(&black)), Some(20..21));
        packed[95 * 64] = 0x10;
        let two = Grey4Frame::from_wire(packed).unwrap();
        assert_eq!(two.changed_rows(Some(&black)), Some(20..96));
        assert_eq!(two.changed_rows(Some(&one)), Some(95..96));
        let pixels = two.to_xrgb8888(20..21, 100);
        assert_eq!(pixels.len(), 128 * 4);
        assert_eq!(pixels[127 * 4..], [17, 17, 17, 0]);
    }

    #[test]
    fn grey8_round_trips_through_packing() {
        let grey: Vec<u8> = (0..DISPLAY_WIDTH * DISPLAY_HEIGHT)
            .map(|index| u8::try_from(index % 256).expect("modulo 256 fits a u8"))
            .collect();
        let frame = Grey4Frame::from_grey8(&grey).unwrap();
        assert_eq!(frame.as_wire().len(), GREY4_FRAME_BYTES);
        // Pixels 0 and 1 are levels 0 and 1; both land in the top nibble
        // of their respective halves, so the byte is 0x00.
        assert_eq!(frame.as_wire()[0], 0x00);
    }
}
