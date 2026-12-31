//! A picture for the panel, and the frame it is sent as.

pub const DISPLAY_WIDTH: u32 = 128;
pub const DISPLAY_HEIGHT: u32 = 96;

const COLUMNS: usize = DISPLAY_WIDTH as usize;
const ROWS: usize = DISPLAY_HEIGHT as usize;

/// A frame as the display server takes it: 16 grey levels, two pixels in a
/// byte, the left one in the high half.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Frame(Vec<u8>);

impl Frame {
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

/// One byte for a pixel, 0 to 15.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Surface {
    width: usize,
    levels: Vec<u8>,
}

impl Surface {
    #[must_use]
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            levels: vec![0; width * height],
        }
    }

    #[must_use]
    pub fn panel() -> Self {
        Self::new(COLUMNS, ROWS)
    }

    #[must_use]
    pub fn width(&self) -> usize {
        self.width
    }

    pub fn rows(&self) -> impl Iterator<Item = &[u8]> {
        self.levels.chunks_exact(self.width.max(1))
    }

    fn index(&self, x: i32, y: i32) -> Option<usize> {
        let (x, y) = (usize::try_from(x).ok()?, usize::try_from(y).ok()?);
        let index = y * self.width + x;
        (x < self.width && index < self.levels.len()).then_some(index)
    }

    /// Set a pixel; outside the surface nothing happens.
    pub fn set(&mut self, x: i32, y: i32, level: u8) {
        if let Some(index) = self.index(x, y) {
            self.levels[index] = level;
        }
    }

    /// Like [`Self::set`], but never darker, for glyphs that overlap.
    pub fn lighten(&mut self, x: i32, y: i32, level: u8) {
        if let Some(index) = self.index(x, y) {
            self.levels[index] = self.levels[index].max(level);
        }
    }

    pub fn fill(&mut self, x: i32, y: i32, width: i32, height: i32, level: u8) {
        for row in y..y + height {
            for column in x..x + width {
                self.set(column, row, level);
            }
        }
    }

    /// The frame for the panel, moved by `shift` and dimmed if asked.
    #[must_use]
    pub fn frame(&self, shift: (i32, i32), dimmed: bool) -> Frame {
        let level = |x: usize, y: usize| {
            let level = if shift == (0, 0) {
                self.levels[y * COLUMNS + x]
            } else {
                let from = |at: usize, by: i32| i32::try_from(at).unwrap_or_default() - by;
                self.index(from(x, shift.0), from(y, shift.1))
                    .map_or(0, |index| self.levels[index])
            };
            if dimmed {
                (level * 3).div_ceil(5)
            } else {
                level
            }
        };
        let mut packed = Vec::with_capacity(COLUMNS * ROWS / 2);
        for y in 0..ROWS {
            for x in (0..COLUMNS).step_by(2) {
                packed.push(level(x, y) << 4 | level(x + 1, y));
            }
        }
        Frame(packed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_has_the_servers_size_and_the_left_pixel_in_the_high_half() {
        let mut surface = Surface::panel();
        surface.set(0, 0, 15);
        surface.set(3, 0, 5);
        surface.set(-1, 5, 15);
        surface.set(128, 5, 15);
        surface.set(0, 96, 15);
        let frame = surface.frame((0, 0), false);
        assert_eq!(frame.bytes().len(), 6144);
        assert_eq!(frame.bytes()[..2], [0xf0, 0x05]);
        assert!(frame.bytes()[2..].iter().all(|pair| *pair == 0));
    }

    #[test]
    fn a_frame_can_be_moved_and_dimmed() {
        let mut surface = Surface::panel();
        surface.set(0, 0, 15);
        surface.set(127, 95, 15);
        let frame = surface.frame((1, 1), true);
        assert_eq!(frame.bytes()[64], 0x09);
        assert_eq!(frame.bytes().iter().filter(|pair| **pair != 0).count(), 1);
    }
}
