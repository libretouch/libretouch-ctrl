//! The progress bar shown while the system starts.
//!
//! The bootloader leaves an empty bar on the panel, and the panel driver keeps
//! it until the first frame. The bar here has the same place and size, so the
//! empty one appears to fill up.
//!
//! It follows the services as they start. Each of them ends a section, which is
//! as long as it usually takes to get there. Within a section the bar follows
//! the clock, but it does not leave the section before the service has started.
//! It gets full when a client takes over the panel.

use std::path::Path;
use std::time::Duration;

use libretouch_panel::{LARGE, SMALL, Surface};

use crate::frame::{DISPLAY_WIDTH, Grey4Frame};

/// The outer size of the bar.
const WIDTH: i32 = 94;
const HEIGHT: i32 = 20;
/// How thick its frame is.
const BORDER: i32 = 2;

const PANEL_WIDTH: i32 = DISPLAY_WIDTH.cast_signed();
const LEFT: i32 = (PANEL_WIDTH - WIDTH) / 2;
/// The bootloader draws it a little below the middle.
const TOP: i32 = 40;
const INNER_WIDTH: i32 = WIDTH - 2 * BORDER;
const INNER_HEIGHT: i32 = HEIGHT - 2 * BORDER;

/// Where the lines of text are: the name above the bar, the version below it.
const NAME_BASELINE: i32 = 29;
const VERSION_BASELINE: i32 = 82;
/// The letters of the name come one after the other, each a little from below.
const LETTER_DELAY: Duration = Duration::from_millis(90);
const LETTER_TIME: Duration = Duration::from_millis(450);
const LETTER_RISE: f32 = 5.0;
/// The version follows when the name is there.
const VERSION_DELAY: Duration = Duration::from_millis(1500);
const VERSION_TIME: Duration = Duration::from_millis(600);

const WHITE: u8 = 15;
const DARK: u8 = 6;
/// The filled part looks like an equalizer. How wide one of its bars is, with
/// the gap to the next one, and how bright the space above it.
const BAND: i32 = 4;
const BEHIND: f32 = 0.13;

/// The services that end a section, and when they usually start, counted from
/// the first frame. The kernel has a directory for each one that has started.
const STEPS: [(&str, Duration); 6] = [
    ("dbus-broker", Duration::from_millis(2450)),
    ("pipewire", Duration::from_millis(4600)),
    ("batahola", Duration::from_millis(5100)),
    ("libretouch-ctrl", Duration::from_millis(11_100)),
    ("systemd-resolved", Duration::from_millis(15_800)),
    ("bluetooth", Duration::from_millis(18_500)),
];
const SERVICES: &str = "/sys/fs/cgroup/system.slice";
/// When a client usually takes over.
const EXPECTED: Duration = Duration::from_millis(25_500);

/// How much of a section is filled in the usual time. From there on it gets
/// slower and slower.
const FULL_SPEED_UNTIL: f32 = 0.9;
/// How much the bar may grow in a second, to catch up after a fast step.
const CATCH_UP: f32 = 0.5;

/// How much of the bar is filled.
#[derive(Debug, Default)]
pub struct Progress {
    /// How many steps are done, and since when.
    done: usize,
    since: Duration,
    /// When the bar was last looked at, and how much was filled then.
    now: Duration,
    filled: f32,
}

impl Progress {
    /// Go on to `now`, which counts from the first frame.
    pub fn update(&mut self, now: Duration) -> f32 {
        self.advance(now, |service| {
            Path::new(SERVICES)
                .join(format!("{service}.service"))
                .exists()
        })
    }

    fn advance(&mut self, now: Duration, started: impl Fn(&str) -> bool) -> f32 {
        while let Some((service, _)) = STEPS.get(self.done)
            && started(service)
        {
            self.done += 1;
            self.since = now;
        }
        let from = match self.done {
            0 => Duration::ZERO,
            done => STEPS[done - 1].1,
        };
        let to = STEPS.get(self.done).map_or(EXPECTED, |step| step.1);
        let length = to.saturating_sub(from).as_secs_f32();
        let elapsed = now.saturating_sub(self.since).as_secs_f32();
        let target =
            (from.as_secs_f32() + length * eased(elapsed / length)) / EXPECTED.as_secs_f32();
        let step = CATCH_UP * now.saturating_sub(self.now).as_secs_f32();
        self.now = now;
        self.filled = target.clamp(self.filled, self.filled + step);
        self.filled
    }
}

/// How much of a section is filled after `time`, 1 being the usual time.
/// Approaches 1, but does not get there.
fn eased(time: f32) -> f32 {
    if time <= 1.0 {
        return time * FULL_SPEED_UNTIL;
    }
    // Continues at the same speed.
    let rest = 1.0 - FULL_SPEED_UNTIL;
    let done = 1.0 - rest * (-(time - 1.0) * FULL_SPEED_UNTIL / rest).exp();
    done.min(0.99)
}

/// How the progress bar comes to its end: the bars of the equalizer rise, then
/// the bar and the version fade out, and the name last.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ending {
    /// How much of the rest of the bar is filled.
    filled: f32,
    /// How far the bars have risen from where they were.
    risen: f32,
    /// How bright the bar and the version still are, and the name.
    bar: f32,
    name: f32,
}

impl Ending {
    /// Before the end.
    pub const NOT_YET: Self = Self {
        filled: 0.0,
        risen: 0.0,
        bar: 1.0,
        name: 1.0,
    };

    /// `elapsed` after the end began, or `None` when it is over.
    #[must_use]
    pub fn after(elapsed: Duration) -> Option<Self> {
        let part = |delay, time| {
            part(
                elapsed,
                Duration::from_millis(delay),
                Duration::from_millis(time),
            )
        };
        let ending = Self {
            filled: part(0, 300),
            risen: part(200, 400),
            bar: 1.0 - part(900, 500),
            name: 1.0 - part(1600, 500),
        };
        (ending.name > 0.0).then_some(ending)
    }

    /// Someone waits to see something else: all fades out at once. `elapsed`
    /// counts from when that began.
    #[must_use]
    pub fn hurried(self, elapsed: Duration) -> Option<Self> {
        let left = 1.0 - part(elapsed, Duration::ZERO, Duration::from_millis(200));
        (left > 0.0).then_some(Self {
            bar: self.bar * left,
            name: self.name * left,
            ..self
        })
    }
}

/// What is on the panel while the system starts: the name, the bar, and the
/// version.
#[derive(Debug)]
pub struct Splash {
    version: String,
}

impl Splash {
    pub fn new(version: String) -> Self {
        Self { version }
    }

    /// The bar filled from the left up to `progress`, which is from 0 to 1,
    /// `elapsed` after the first frame. The texts are not in the bootloader's
    /// picture, so they fade in.
    #[must_use]
    pub fn frame(&self, progress: f32, elapsed: Duration, ending: Ending) -> Grey4Frame {
        let mut picture = Surface::panel();
        draw_name(&mut picture, elapsed, ending.name);
        let shown = part(elapsed, VERSION_DELAY, VERSION_TIME);
        let level = scaled(DARK, shown * ending.bar);
        let left = (PANEL_WIDTH - SMALL.width(&self.version)) / 2;
        SMALL.draw(&mut picture, &self.version, left, VERSION_BASELINE, level);

        let progress = progress + (1.0 - progress) * ending.filled;
        picture.fill(LEFT, TOP, WIDTH, HEIGHT, scaled(WHITE, ending.bar));
        for column in 0..INNER_WIDTH {
            for row in 0..INNER_HEIGHT {
                let level = fill_level(progress, elapsed, ending.risen, column, row) * ending.bar;
                picture.set(
                    LEFT + BORDER + column,
                    TOP + BORDER + row,
                    scaled(WHITE, level),
                );
            }
        }
        Grey4Frame::from_wire(picture.frame((0, 0), false).into_bytes())
            .expect("a picture for the panel has the size of a frame")
    }
}

fn draw_name(picture: &mut Surface, elapsed: Duration, brightness: f32) {
    const NAME: &str = "libretouch";
    let mut left = (PANEL_WIDTH - LARGE.width(NAME)) / 2;
    let mut delay = Duration::ZERO;
    for (at, letter) in NAME.char_indices() {
        let letter = &NAME[at..at + letter.len_utf8()];
        // Fast at first, then slower.
        let shown = 1.0 - (1.0 - part(elapsed, delay, LETTER_TIME)).powi(3);
        let baseline = NAME_BASELINE + rounded(LETTER_RISE * (1.0 - shown));
        LARGE.draw(
            picture,
            letter,
            left,
            baseline,
            scaled(WHITE, shown * brightness),
        );
        left += LARGE.width(letter);
        delay += LETTER_DELAY;
    }
}

/// How far something is, from 0 to 1, that begins after `delay` and takes
/// `time`.
fn part(elapsed: Duration, delay: Duration, time: Duration) -> f32 {
    (elapsed.saturating_sub(delay).as_secs_f32() / time.as_secs_f32()).min(1.0)
}

/// `level` reduced to a part of it.
fn scaled(level: u8, part: f32) -> u8 {
    u8::try_from(rounded(f32::from(level) * part)).unwrap_or(level)
}

#[expect(clippy::cast_possible_truncation, reason = "all values are small")]
fn rounded(value: f32) -> i32 {
    value.round() as i32
}

/// How bright a pixel of the inside is, compared to white.
#[expect(clippy::cast_precision_loss, reason = "all values are small")]
fn fill_level(progress: f32, elapsed: Duration, risen: f32, column: i32, row: i32) -> f32 {
    // The column at the edge is darker according to how much of it is filled,
    // so that the bar grows smoothly.
    let filled = (progress * INNER_WIDTH as f32 - column as f32).clamp(0.0, 1.0);
    if filled <= 0.0 || column % BAND == BAND - 1 {
        return 0.0;
    }
    // Two waves with different speeds hardly ever look the same again.
    let (time, band) = (elapsed.as_secs_f32(), (column / BAND) as f32);
    let slow = (time * 5.1 + band * 1.9).sin();
    let fast = (time * 7.7 + band * 0.83 + 1.0).sin();
    let height = 0.5 + 0.28 * slow + 0.22 * fast;
    let height = (height + (1.0 - height) * risen) * INNER_HEIGHT as f32;
    let covered = (height.max(2.0) - (INNER_HEIGHT - 1 - row) as f32).clamp(0.0, 1.0);
    filled * (BEHIND + (1.0 - BEHIND) * covered)
}

/// The version of the system, as the web page shows it, from `os-release`.
pub fn version(os_release: &str) -> String {
    os_release
        .lines()
        .find_map(|line| line.strip_prefix("VERSION_ID="))
        .map(|value| format!("Version {}", value.trim_matches('"')))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(frame: &Grey4Frame, x: usize, y: usize) -> u8 {
        // The even pixel is in the high nibble.
        let pair = frame.as_wire()[y * 64 + x / 2];
        if x.is_multiple_of(2) {
            pair >> 4
        } else {
            pair & 0x0F
        }
    }

    fn bar(progress: f32, elapsed: Duration) -> Grey4Frame {
        Splash::new("Version 1.0".into()).frame(progress, elapsed, Ending::NOT_YET)
    }

    #[test]
    fn the_empty_bar_is_where_the_bootloader_draws_it() {
        let frame = bar(0.0, Duration::ZERO);
        for y in 0..96 {
            for x in 0..128 {
                let outer = (17..111).contains(&x) && (40..60).contains(&y);
                let inner = (19..109).contains(&x) && (42..58).contains(&y);
                let want = if outer && !inner { 15 } else { 0 };
                assert_eq!(pixel(&frame, x, y), want, "at {x}, {y}");
            }
        }
    }

    #[test]
    fn it_fills_from_the_left_with_moving_bars() {
        let at = |millis| bar(0.5, Duration::from_millis(millis));
        for millis in (0..5000).step_by(50) {
            let frame = at(millis);
            // The lowest row is lit in every bar, and nothing right of them.
            assert!((19..64).all(|x| (pixel(&frame, x, 57) == 15) == ((x - 19) % 4 != 3)));
            assert!((64..109).all(|x| (42..58).all(|y| pixel(&frame, x, y) == 0)));
        }
        assert_ne!(at(1000), at(1200));
    }

    #[test]
    fn at_the_end_the_bars_rise_and_then_all_goes() {
        let start = Duration::from_secs(20);
        let frame = |millis| {
            let after = Duration::from_millis(millis);
            Ending::after(after)
                .map(|ending| Splash::new("Version 1.0".into()).frame(0.9, start + after, ending))
        };
        let full = frame(700).unwrap();
        let top = |x| pixel(&full, x, 42);
        assert!((19..109).all(|x| top(x) == if (x - 19) % 4 == 3 { 0 } else { 15 }));

        let brightest = |frame: &Grey4Frame, rows: std::ops::Range<usize>| {
            rows.flat_map(|y| (0..128).map(move |x| (x, y)))
                .map(|(x, y)| pixel(frame, x, y))
                .max()
        };
        let name_only = frame(1500).unwrap();
        assert_eq!(brightest(&name_only, 0..40), Some(15));
        assert_eq!(brightest(&name_only, 40..96), Some(0));
        assert!(frame(2100).is_none());
    }

    #[test]
    fn a_hurried_end_takes_no_time() {
        let ending = Ending::NOT_YET.hurried(Duration::from_millis(100)).unwrap();
        assert!(ending.name < 0.6 && ending.bar < 0.6);
        assert_eq!(ending.hurried(Duration::from_millis(200)), None);
    }

    /// Start with the services starting at the given times, in milliseconds.
    fn boot(starts: [u64; 6], until: u64) -> Vec<f32> {
        let mut progress = Progress::default();
        (0..until / 50)
            .map(|frame| {
                let now = frame * 50;
                progress.advance(Duration::from_millis(now), |service| {
                    let step = STEPS.iter().position(|step| step.0 == service).unwrap();
                    starts[step] <= now
                })
            })
            .collect()
    }

    #[test]
    fn it_grows_steadily_when_all_is_as_usual() {
        let filled = boot([2450, 4600, 5100, 11_100, 15_800, 18_500], 25_500);
        assert!(filled.is_sorted());
        assert!(filled.windows(2).all(|pair| pair[1] - pair[0] < 0.026));
        assert!((0.9..1.0).contains(filled.last().unwrap()));
    }

    #[test]
    fn it_stays_in_front_of_a_service_that_does_not_start() {
        let batahola = STEPS[2].1.as_secs_f32() / EXPECTED.as_secs_f32();
        let filled = *boot([2450, 4600, u64::MAX, u64::MAX, u64::MAX, u64::MAX], 60_000)
            .last()
            .unwrap();
        assert!(filled < batahola && filled > batahola - 0.01);
    }

    #[test]
    fn it_catches_up_smoothly_when_all_have_started() {
        let filled = boot([0; 6], 9000);
        assert!(filled.is_sorted());
        assert!(filled.windows(2).all(|pair| pair[1] - pair[0] < 0.026));
        assert!((0.9..1.0).contains(filled.last().unwrap()));
    }

    #[test]
    fn the_texts_fade_in_and_keep_clear_of_the_bar_and_the_edges() {
        let frame = bar(0.0, Duration::from_secs(3));
        let lit = |rows: std::ops::Range<usize>| {
            rows.flat_map(|y| (0..128).map(move |x| (x, y)))
                .filter(|(x, y)| pixel(&frame, *x, *y) > 0)
                .collect::<Vec<_>>()
        };
        let (name, version) = (lit(0..40), lit(60..96));
        assert!(name.iter().all(|(x, y)| (8..120).contains(x) && *y < 36));
        assert!(version.iter().all(|(x, y)| (8..120).contains(x) && *y > 66));
        let brightest =
            |lit: &[(usize, usize)]| lit.iter().map(|(x, y)| pixel(&frame, *x, *y)).max();
        assert_eq!(brightest(&name), Some(15));
        assert_eq!(brightest(&version), Some(6));
    }

    #[test]
    fn the_name_comes_letter_by_letter_and_then_the_version() {
        let brightest = |millis, columns: std::ops::Range<usize>, rows: std::ops::Range<usize>| {
            let frame = bar(0.0, Duration::from_millis(millis));
            rows.flat_map(|y| columns.clone().map(move |x| (x, y)))
                .map(|(x, y)| pixel(&frame, x, y))
                .max()
        };
        assert_eq!(brightest(0, 0..128, 0..40), Some(0));
        assert_eq!(brightest(500, 0..30, 0..40), Some(15));
        assert_eq!(brightest(500, 100..128, 0..40), Some(0));
        assert_eq!(brightest(1400, 100..128, 0..40), Some(15));
        assert_eq!(brightest(1400, 0..128, 60..96), Some(0));
        assert_eq!(brightest(2200, 0..128, 60..96), Some(6));
    }

    #[test]
    fn the_version_is_the_one_of_the_system() {
        assert_eq!(version("ID=x\nVERSION_ID=\"0.3\"\n"), "Version 0.3");
        assert_eq!(version(""), "");
    }
}
