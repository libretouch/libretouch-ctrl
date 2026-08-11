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
        // RGBA so the decoder composites frame disposal for us. GIFs animate
        // by patching regions of the previous frame; asking for indexed data
        // would mean reimplementing that compositing here to no benefit.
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

        let mut frames = Vec::new();
        while let Some(frame) = decoder.read_next_frame()? {
            let grey: Vec<u8> = frame
                .buffer
                .chunks_exact(4)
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
                width: u32::from(frame.width),
                height: u32::from(frame.height),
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

    #[test]
    fn missing_file_is_an_error_not_a_panic() {
        // The unit must still come up and serve clients if the animation is
        // missing; main() treats this as "skip the splash".
        assert!(Splash::load(Path::new("/nonexistent/boot.gif")).is_err());
    }
}
