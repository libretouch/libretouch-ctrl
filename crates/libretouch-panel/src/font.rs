//! The display's bitmap fonts. `tools/make-display-fonts.py` makes them and
//! describes the format.

use crate::surface::Surface;

/// Titles, codes and the volume.
pub const LARGE: Font = Font::new(include_bytes!("../fonts/large.font"));
/// The line under the title.
pub const MEDIUM: Font = Font::new(include_bytes!("../fonts/medium.font"));
/// The line at the bottom.
pub const SMALL: Font = Font::new(include_bytes!("../fonts/small.font"));

const HEADER: usize = 4;
const ENTRY: usize = 12;

#[derive(Clone, Copy, Debug)]
pub struct Font {
    data: &'static [u8],
}

#[derive(Clone, Copy, Debug)]
struct Glyph {
    advance: i32,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    pixels: &'static [u8],
}

impl Font {
    const fn new(data: &'static [u8]) -> Self {
        Self { data }
    }

    /// Rows above the baseline that a glyph may use.
    #[must_use]
    pub fn ascent(self) -> i32 {
        i32::from(self.data[0])
    }

    /// Rows a line of text may use in all.
    #[must_use]
    pub fn height(self) -> i32 {
        self.ascent() + i32::from(self.data[1])
    }

    fn entry(self, index: usize) -> &'static [u8] {
        &self.data[HEADER + index * ENTRY..][..ENTRY]
    }

    fn count(self) -> usize {
        usize::from(u16::from_le_bytes([self.data[2], self.data[3]]))
    }

    fn find(self, character: char) -> Option<Glyph> {
        let code = u16::try_from(u32::from(character)).ok()?;
        let (mut low, mut high) = (0, self.count());
        while low < high {
            let middle = usize::midpoint(low, high);
            let entry = self.entry(middle);
            match u16::from_le_bytes([entry[0], entry[1]]).cmp(&code) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => {
                    let offset = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]);
                    let pixels = HEADER + self.count() * ENTRY + offset as usize;
                    return Some(Glyph {
                        advance: entry[2].into(),
                        left: i8::from_le_bytes([entry[3]]).into(),
                        top: i8::from_le_bytes([entry[4]]).into(),
                        width: entry[5].into(),
                        height: entry[6].into(),
                        pixels: &self.data[pixels..],
                    });
                }
            }
        }
        None
    }

    /// The glyphs of a text. Combining marks are left out, so a decomposed
    /// letter shows without its accent; other unknown characters show as `?`.
    fn glyphs(self, text: &str) -> impl Iterator<Item = Glyph> {
        text.chars()
            .filter(|character| {
                !character.is_control() && !matches!(character, '\u{300}'..='\u{36f}')
            })
            .filter_map(move |character| self.find(character).or_else(|| self.find('?')))
    }

    #[must_use]
    pub fn width(self, text: &str) -> i32 {
        self.glyphs(text).map(|glyph| glyph.advance).sum()
    }

    pub fn draw(self, target: &mut Surface, text: &str, mut x: i32, baseline: i32, level: u8) {
        for glyph in self.glyphs(text) {
            let stride = (glyph.width + 1) / 2;
            for row in 0..glyph.height {
                for column in 0..glyph.width {
                    let index = usize::try_from(row * stride + column / 2).unwrap_or_default();
                    let pair = glyph.pixels[index];
                    let value = if column % 2 == 0 {
                        pair >> 4
                    } else {
                        pair & 0xf
                    };
                    target.lighten(
                        x + glyph.left + column,
                        baseline - glyph.top + row,
                        value * level / 15,
                    );
                }
            }
            x += glyph.advance;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_glyph_is_found_and_inside_the_data() {
        for font in [LARGE, MEDIUM, SMALL] {
            for index in 0..font.count() {
                let entry = font.entry(index);
                let code = u16::from_le_bytes([entry[0], entry[1]]);
                let glyph = font.find(char::from_u32(code.into()).unwrap()).unwrap();
                let bytes = (glyph.width + 1) / 2 * glyph.height;
                assert!(glyph.pixels.len() >= usize::try_from(bytes).unwrap());
                assert!(glyph.top <= font.ascent());
                assert!(glyph.height - glyph.top <= font.height() - font.ascent());
            }
        }
    }

    #[test]
    fn accents_have_their_own_glyphs_and_unknown_characters_a_question_mark() {
        for font in [LARGE, MEDIUM, SMALL] {
            for character in "äöüßÄÖÜéñøåčşțž–’…€".chars() {
                assert!(font.find(character).is_some(), "{character}");
            }
            assert_eq!(font.width("日"), font.width("?"));
            assert_eq!(font.width("u\u{308}\n"), font.width("u"));
        }
    }
}
