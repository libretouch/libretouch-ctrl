//! The boot animation.
//!
//! Decoded up front rather than streamed. The GIF is 128x96 and about fifty
//! frames -- 6 KB each once packed, so under 400 KB resident -- and decoding
//! ahead of time means a slow frame cannot stall the animation partway
//! through, which is exactly when it would be noticed.
//!
//! Owning the animation here, rather than in a separate player process, is
//! what makes the loop-aware handover possible at all: the server knows where
//! the loop seam is, so it can wait for it before giving the panel to a
//! client. A separate player could only be killed mid-frame.

use std::path::Path;
use std::time::Duration;

use crate::frame::{DISPLAY_HEIGHT, DISPLAY_WIDTH, Grey4Frame};

/// Bytes per pixel in the decoder's RGBA output.
const CHANNELS: usize = 4;

/// One decoded frame and how long it should stay up.
#[derive(Clone, Debug)]
pub struct SplashFrame {
    pub frame: Grey4Frame,
    pub delay: Duration,
}

#[derive(Debug)]
pub struct Splash {
    frames: Vec<SplashFrame>,
    index: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum SplashError {
    #[error("read {path}: {source}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("decode: {0}")]
    Decode(#[from] gif::DecodingError),
    #[error("animation is {width}x{height}, panel is {DISPLAY_WIDTH}x{DISPLAY_HEIGHT}")]
    WrongSize { width: u32, height: u32 },
    #[error("animation has no frames")]
    Empty,
}

impl Splash {
    /// Decode every frame of the animation.
    pub fn load(path: &Path) -> Result<Self, SplashError> {
        let file = std::fs::File::open(path).map_err(|source| SplashError::Read {
            path: path.display().to_string(),
            source,
        })?;
        let mut options = gif::DecodeOptions::new();
        // RGBA so palette lookup and transparency are already resolved. The
        // decoder still does *not* composite frames onto the canvas -- that is
        // done below.
        options.set_color_output(gif::ColorOutput::RGBA);
        let mut decoder = options.read_info(file)?;

        if u32::from(decoder.width()) != DISPLAY_WIDTH
            || u32::from(decoder.height()) != DISPLAY_HEIGHT
        {
            return Err(SplashError::WrongSize {
                width: u32::from(decoder.width()),
                height: u32::from(decoder.height()),
            });
        }

        // Composite onto a persistent canvas.  A GIF frame is a *sub-rectangle*
        // patch of the previous image, and the gif crate hands back only that
        // rectangle -- it does not composite for us, whatever ColorOutput is
        // asked for.  Taking `frame.buffer` as a whole image is what made the
        // boot animation decode as "1x1" on hardware and disabled the splash
        // entirely.
        let canvas_pixels = DISPLAY_WIDTH as usize * DISPLAY_HEIGHT as usize;
        let mut canvas = vec![0u8; canvas_pixels * CHANNELS];
        let mut frames = Vec::new();

        while let Some(frame) = decoder.read_next_frame()? {
            // Disposal applies to what was on the canvas *before* this frame,
            // so snapshot first for the Previous method.
            let snapshot =
                matches!(frame.dispose, gif::DisposalMethod::Previous).then(|| canvas.clone());

            let left = usize::from(frame.left);
            let top = usize::from(frame.top);
            let width = usize::from(frame.width);
            let height = usize::from(frame.height);
            if left + width > DISPLAY_WIDTH as usize || top + height > DISPLAY_HEIGHT as usize {
                return Err(SplashError::WrongSize {
                    width: u32::try_from(left + width).unwrap_or(u32::MAX),
                    height: u32::try_from(top + height).unwrap_or(u32::MAX),
                });
            }

            for row in 0..height {
                for column in 0..width {
                    let source = (row * width + column) * CHANNELS;
                    // A transparent pixel leaves whatever was underneath, which
                    // is the whole point of the patching scheme.
                    if frame.buffer[source + 3] == 0 {
                        continue;
                    }
                    let target = ((top + row) * DISPLAY_WIDTH as usize + left + column) * CHANNELS;
                    canvas[target..target + CHANNELS]
                        .copy_from_slice(&frame.buffer[source..source + CHANNELS]);
                }
            }

            let grey: Vec<u8> = canvas
                .chunks_exact(CHANNELS)
                .map(|pixel| {
                    // Rec. 601 luma. The source art is greyscale already, so
                    // any sane weighting agrees; this one is stated so a
                    // colour frame degrades predictably rather than by
                    // whichever channel happened to be sampled.
                    let [r, g, b] = [
                        u32::from(pixel[0]),
                        u32::from(pixel[1]),
                        u32::from(pixel[2]),
                    ];
                    u8::try_from((r * 299 + g * 587 + b * 114) / 1000).unwrap_or(u8::MAX)
                })
                .collect();
            let packed = Grey4Frame::from_grey8(&grey).map_err(|_| SplashError::WrongSize {
                width: DISPLAY_WIDTH,
                height: DISPLAY_HEIGHT,
            })?;
            frames.push(SplashFrame {
                frame: packed,
                // GIF delays are in hundredths of a second. Zero means "as
                // fast as possible", which every renderer clamps; 100 ms
                // matches what browsers settle on and keeps a malformed file
                // from spinning the CPU.
                delay: match frame.delay {
                    0 => Duration::from_millis(100),
                    ticks => Duration::from_millis(u64::from(ticks) * 10),
                },
            });

            match frame.dispose {
                gif::DisposalMethod::Background => {
                    for row in 0..height {
                        let start = ((top + row) * DISPLAY_WIDTH as usize + left) * CHANNELS;
                        canvas[start..start + width * CHANNELS].fill(0);
                    }
                }
                gif::DisposalMethod::Previous => {
                    if let Some(snapshot) = snapshot {
                        canvas = snapshot;
                    }
                }
                gif::DisposalMethod::Any | gif::DisposalMethod::Keep => {}
            }
        }

        if frames.is_empty() {
            return Err(SplashError::Empty);
        }
        tracing::info!(
            frames = frames.len(),
            total_ms = frames.iter().map(|f| f.delay.as_millis()).sum::<u128>(),
            "boot animation loaded"
        );
        Ok(Self { frames, index: 0 })
    }

    /// How many frames the animation has.
    #[cfg(test)]
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// The frame to show now.
    #[must_use]
    pub fn current(&self) -> &SplashFrame {
        &self.frames[self.index]
    }

    /// Advance, reporting whether that completed a loop.
    ///
    /// The return value is the handover seam: the phase machine uses it to
    /// decide when a waiting client may take the panel.
    pub fn advance(&mut self) -> LoopState {
        self.index += 1;
        if self.index >= self.frames.len() {
            self.index = 0;
            LoopState::Completed
        } else {
            LoopState::Running
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoopState {
    Running,
    Completed,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real artwork, which is what actually broke: its frames are
    /// sub-rectangle patches, so reading `frame.buffer` as a whole image
    /// decoded as "1x1" and disabled the splash on hardware.
    #[test]
    fn the_shipped_animation_decodes() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../libretouch/sources/meta-libretouch")
            .join("recipes-graphics/libretouch-gif-player/files/libretouch.gif");
        if !path.exists() {
            // The layer is not always checked out beside this repo.
            return;
        }
        let splash = Splash::load(&path).expect("the shipped animation must decode");
        assert!(
            splash.frame_count() > 1,
            "expected an animation, not a still"
        );
    }

    #[test]
    fn missing_file_is_an_error_not_a_panic() {
        // The unit must still come up and serve clients if the animation is
        // missing; main() treats this as "skip the splash".
        assert!(Splash::load(Path::new("/nonexistent/boot.gif")).is_err());
    }
}
