#![deny(unsafe_code)]
//! Pictures and text for the display, for the programs that draw on it.

mod font;
mod surface;

pub use font::{Font, LARGE, MEDIUM, SMALL};
pub use surface::{DISPLAY_HEIGHT, DISPLAY_WIDTH, Frame, Surface};
