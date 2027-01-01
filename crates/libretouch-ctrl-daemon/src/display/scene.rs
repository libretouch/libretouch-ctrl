//! What the views look like, and how they move.
//!
//! A scene is drawn once when its view changes. Text too long for the panel
//! is drawn as a strip of its own, so a scrolling step only copies the part
//! in sight. Everything that moves is a function of the time since the scene
//! began, which keeps this free of timers.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "positions on a small panel and short times"
)]

use std::time::{Duration, Instant};

use libretouch_ctrl_core::{PlaybackStatus, WifiSetupMethod, WifiSetupView};
use qrcodegen::{QrCode, QrCodeEcc};

use super::{DisplayView, Progress};
use libretouch_panel::{DISPLAY_HEIGHT, DISPLAY_WIDTH, Font, Frame, LARGE, MEDIUM, SMALL, Surface};

const PANEL_WIDTH: i32 = DISPLAY_WIDTH as i32;
/// The panel's left and right edges are hidden when seen from the side.
const MARGIN: i32 = 8;
const INNER_WIDTH: i32 = PANEL_WIDTH - 2 * MARGIN;

const BRIGHT: u8 = 15;
const NORMAL: u8 = 11;
const DIM: u8 = 8;

/// How long a long text rests before it scrolls, the time for one pixel, the
/// space before the text comes round again, and how often it does.
///
/// The rest is a whole number of steps, so that every step of every line falls
/// on the same beat.
const SCROLL_STEP: Duration = Duration::from_millis(35);
const SCROLL_REST: Duration = Duration::from_millis(35 * 43);
const SCROLL_GAP: i32 = 32;
const SCROLL_ROUNDS: u32 = 2;
/// Columns over which a long text fades out at the sides.
const FADE: usize = 6;

const VOLUME_SHOWN: Duration = Duration::from_secs(2);

/// The progress bar, below the last line.
const PROGRESS_TOP: i32 = 90;
const PROGRESS_HEIGHT: i32 = 2;
/// The bar waits for a scrolling step this close, which draws it along.
const PROGRESS_WAITS: Duration = Duration::from_millis(100);

/// Against burn-in: an unchanged picture moves a pixel every minute, and
/// after some minutes it is dimmed.
const SHIFT_AFTER: Duration = Duration::from_mins(1);
const SHIFTS: [(i32, i32); 8] = [
    (0, 0),
    (1, 0),
    (1, 1),
    (0, 1),
    (-1, 1),
    (-1, 0),
    (-1, -1),
    (0, -1),
];
const DIM_AFTER: u32 = 5;

/// A code alternates with the page that says what it is for.
const HINT_SHOWN: Duration = Duration::from_secs(3);
const CODE_SHOWN: Duration = Duration::from_secs(12);

/// A text too long for the panel. One round shows its whole width.
#[derive(Debug)]
struct Strip {
    pixels: Surface,
    top: i32,
}

impl Strip {
    fn draw(&self, target: &mut Surface, offset: usize) {
        let columns = INNER_WIDTH as usize;
        for (y, row) in (self.top..).zip(self.pixels.rows()) {
            for column in 0..columns {
                // At rest the beginning is readable in full.
                let left = if offset == 0 { FADE } else { column };
                let visible = (left.min(columns - 1 - column) + 1).min(FADE + 1) as u8;
                let level = row[(offset + column) % row.len()] * visible / (FADE as u8 + 1);
                target.lighten(MARGIN + column as i32, y, level);
            }
        }
    }
}

#[derive(Debug)]
struct Page {
    still: Surface,
    strips: Vec<Strip>,
}

impl Page {
    fn new() -> Self {
        Self {
            still: Surface::panel(),
            strips: Vec::new(),
        }
    }

    /// Add a centred line; one too long for the panel scrolls.
    fn line(mut self, font: Font, text: &str, baseline: i32, level: u8) -> Self {
        let width = font.width(text);
        if width <= INNER_WIDTH {
            let left = (PANEL_WIDTH - width) / 2;
            font.draw(&mut self.still, text, left, baseline, level);
        } else {
            let mut pixels = Surface::new((width + SCROLL_GAP) as usize, font.height() as usize);
            font.draw(&mut pixels, text, 0, font.ascent(), level);
            self.strips.push(Strip {
                pixels,
                top: baseline - font.ascent(),
            });
        }
        self
    }

    fn at(&self, elapsed: Duration) -> Surface {
        let mut surface = self.still.clone();
        let step = self.step(elapsed);
        for strip in &self.strips {
            // A shorter line is back at its beginning and waits for the
            // longest, so that they set off together again.
            let offset = if step < strip.pixels.width() { step } else { 0 };
            strip.draw(&mut surface, offset);
        }
        surface
    }

    /// The time in which the longest line scrolls through once.
    fn round(&self) -> Option<Duration> {
        let width = self.strips.iter().map(|strip| strip.pixels.width()).max()?;
        Some(SCROLL_REST + SCROLL_STEP * width as u32)
    }

    /// How many columns the lines have moved in this round.
    fn step(&self, elapsed: Duration) -> usize {
        let Some(round) = self.round() else { return 0 };
        if elapsed >= round * SCROLL_ROUNDS {
            return 0;
        }
        let within = Duration::from_nanos((elapsed.as_nanos() % round.as_nanos()) as u64);
        (within.saturating_sub(SCROLL_REST).as_millis() / SCROLL_STEP.as_millis()) as usize
    }

    fn next_change(&self, elapsed: Duration) -> Option<Duration> {
        let round = self.round()?;
        let rounds = (elapsed.as_nanos() / round.as_nanos()) as u32;
        let next = self.step(elapsed) as u32 + 1;
        (rounds < SCROLL_ROUNDS).then(|| round * rounds + SCROLL_REST + SCROLL_STEP * next)
    }
}

#[derive(Debug)]
enum Scene {
    Page(Page),
    /// A page with a hint, and the code it is about.
    Code {
        hint: Page,
        code: Page,
    },
}

impl Scene {
    fn at(&self, elapsed: Duration) -> Surface {
        match self {
            Self::Page(page) => page.at(elapsed),
            Self::Code { hint, code } => {
                let within = elapsed.as_millis() % (HINT_SHOWN + CODE_SHOWN).as_millis();
                if within < HINT_SHOWN.as_millis() {
                    hint.at(elapsed)
                } else {
                    code.at(elapsed)
                }
            }
        }
    }

    fn next_change(&self, elapsed: Duration) -> Option<Duration> {
        match self {
            Self::Page(page) => page.next_change(elapsed),
            Self::Code { .. } => {
                let round = HINT_SHOWN + CODE_SHOWN;
                let start = round * (elapsed.as_millis() / round.as_millis()) as u32;
                let code = start + HINT_SHOWN;
                Some(if elapsed < code { code } else { start + round })
            }
        }
    }
}

/// A title, a second line and a last line. Without a second line the title
/// is in the middle.
fn page(title: &str, second: &str, last: &str) -> Page {
    let page = Page::new();
    let page = if second.is_empty() {
        page.line(LARGE, title, 50, BRIGHT)
    } else {
        page.line(LARGE, title, 36, BRIGHT)
            .line(MEDIUM, second, 57, NORMAL)
    };
    page.line(SMALL, last, 80, DIM)
}

/// A six-digit code in two groups, with what it is for and what to do.
fn code_page(title: &str, code: &str, hints: [&str; 2]) -> Page {
    let code = match code.split_at_checked(3) {
        Some((first, second)) if code.len() == 6 => format!("{first} {second}"),
        _ => code.into(),
    };
    Page::new()
        .line(MEDIUM, title, 18, NORMAL)
        .line(LARGE, &code, 48, BRIGHT)
        .line(SMALL, hints[0], 70, DIM)
        .line(SMALL, hints[1], 84, DIM)
}

fn volume_page(percent: u8, muted: bool) -> Page {
    if muted {
        return Page::new().line(LARGE, "Muted", 54, BRIGHT);
    }
    let mut page =
        Page::new()
            .line(SMALL, "Volume", 24, DIM)
            .line(LARGE, &percent.to_string(), 52, BRIGHT);
    let filled = INNER_WIDTH * i32::from(percent) / 100;
    page.still.fill(MARGIN, 68, INNER_WIDTH, 4, 3);
    page.still.fill(MARGIN, 68, filled, 4, BRIGHT);
    page
}

/// A QR code as large as fits, dark on a lit square: many scanners do not
/// read inverted ones.
fn qr_page(text: &str) -> Option<Page> {
    let side = DISPLAY_HEIGHT as i32;
    let code = QrCode::encode_text(text, QrCodeEcc::Low).ok()?;
    // Two modules of margin at least; the standard's four would halve the
    // module size of the longer codes.
    let scale = side / (code.size() + 4);
    if scale == 0 {
        return None;
    }
    let margin = (side - code.size() * scale) / 2;
    let left = (PANEL_WIDTH - side) / 2;
    let mut page = Page::new();
    for y in 0..side {
        for x in 0..side {
            let dark = code.get_module(
                (x - margin).div_euclid(scale),
                (y - margin).div_euclid(scale),
            );
            page.still.set(left + x, y, if dark { 0 } else { BRIGHT });
        }
    }
    Some(page)
}

/// The ways to set up Wi-Fi, the selected one on a bar.
fn wifi_menu(selected: WifiSetupMethod) -> Page {
    let mut page = Page::new().line(MEDIUM, "Wi-Fi setup", 16, NORMAL);
    for (method, text, top) in [
        (WifiSetupMethod::Network, "Any phone", 24),
        (WifiSetupMethod::EasyConnect, "Android sharing", 46),
    ] {
        let level = if method == selected {
            page.still.fill(MARGIN, top, INNER_WIDTH, 20, 4);
            BRIGHT
        } else {
            DIM
        };
        page = page.line(MEDIUM, text, top + 15, level);
    }
    page.line(SMALL, "Volume: select", 78, DIM)
        .line(SMALL, "AUX: start", 91, DIM)
}

/// What to do with the code that follows.
fn steps_page(title: &str, steps: [&str; 3]) -> Page {
    let mut page = Page::new().line(MEDIUM, title, 20, BRIGHT);
    for (step, baseline) in steps.into_iter().zip([46, 64, 82]) {
        page = page.line(MEDIUM, step, baseline, NORMAL);
    }
    page
}

fn wifi_scene(view: &WifiSetupView) -> Scene {
    let (text, hint) = match view {
        WifiSetupView::Menu { selected } => return Scene::Page(wifi_menu(*selected)),
        WifiSetupView::EasyConnect { uri } => (
            uri,
            steps_page(
                "Android sharing",
                ["Wi-Fi details,", "Add device,", "scan the code"],
            ),
        ),
        WifiSetupView::JoinNetwork { code } => (
            code,
            steps_page(
                "Step 1 of 2",
                ["Scan the code", "with the camera", "to join"],
            ),
        ),
        WifiSetupView::OpenApp { url } => (
            url,
            steps_page(
                "Step 2 of 2",
                ["No page yet?", "Scan the next", "code instead"],
            ),
        ),
        WifiSetupView::Connecting => return Scene::Page(page("Wi-Fi", "Connecting…", "")),
        WifiSetupView::Connected { ssid } => {
            return Scene::Page(page("Wi-Fi", ssid, "Connected"));
        }
        WifiSetupView::Failed { reason } => {
            return Scene::Page(page("Wi-Fi", reason, "Setup failed"));
        }
        WifiSetupView::Starting => return Scene::Page(page("Wi-Fi", "Starting…", "")),
    };
    match qr_page(text) {
        Some(code) => Scene::Code { hint, code },
        None => Scene::Page(page("Wi-Fi", "Code too long", "Power: back")),
    }
}

fn scene(view: &DisplayView) -> Scene {
    Scene::Page(match view {
        // The version is here because this frame is the one thing guaranteed
        // to be drawn: if you can read it, the SPI panel, DRM device, mode
        // set and renderer all work, and you know which build is running
        // without shell access.
        DisplayView::Splash => page(
            "libretouch",
            "",
            concat!("Version ", env!("CARGO_PKG_VERSION")),
        ),
        DisplayView::Starting => page("libretouch", "", "Starting…"),
        DisplayView::Standby => Page::new(),
        DisplayView::BluetoothPairing { passkey } => {
            code_page("Bluetooth", passkey, ["Confirm on the phone", ""])
        }
        DisplayView::BluetoothPairingReady => page("Pairing", "Bluetooth", "Choose this speaker"),
        DisplayView::Confirm { name, code } => code_page(name, code, ["AUX: allow", "Power: deny"]),
        DisplayView::WifiSetup(view) => return wifi_scene(view),
        DisplayView::Degraded { subsystem, detail } => page("Problem", subsystem, detail),
        DisplayView::Active {
            source,
            title,
            artist,
            muted,
            status,
            ..
        } => {
            let state = match status {
                _ if *muted => "muted",
                PlaybackStatus::Paused => "paused",
                PlaybackStatus::Buffering => "loading",
                PlaybackStatus::Playing | PlaybackStatus::Stopped => "",
            };
            let (title, source) = match (title.as_str(), source.as_str()) {
                ("", "") => ("Ready", ""),
                ("", source) => (source, ""),
                (title, source) => (title, source),
            };
            let last = match (source, state) {
                ("", state) => state.into(),
                (source, "") => source.into(),
                (source, state) => format!("{source} · {state}"),
            };
            page(title, artist, &last)
        }
    })
}

/// The view on the display and its place in time.
#[derive(Debug)]
pub struct Player {
    view: DisplayView,
    scene: Scene,
    /// When the scene began; with the volume shown over it, in the future or
    /// moved on by that time, so that a scrolling text continues.
    started: Instant,
    volume: Option<(Page, Instant)>,
    /// When something last changed.
    changed: Instant,
}

impl Player {
    pub fn new(view: DisplayView, now: Instant) -> Self {
        Self {
            scene: scene(&view),
            view,
            started: now,
            volume: None,
            changed: now,
        }
    }

    pub fn set_view(&mut self, view: DisplayView, now: Instant) {
        if view == self.view {
            return;
        }
        // Playback that is elsewhere now moves the bar and nothing else.
        if let (
            DisplayView::Active { progress: old, .. },
            DisplayView::Active { progress: new, .. },
        ) = (&mut self.view, &view)
        {
            *old = *new;
            if view == self.view {
                return;
            }
        }
        let volume = match (&self.view, &view) {
            (
                DisplayView::Active {
                    volume_percent: old,
                    muted: was_muted,
                    ..
                },
                DisplayView::Active {
                    volume_percent,
                    muted,
                    ..
                },
            ) if (old, was_muted) != (volume_percent, muted) => {
                Some(volume_page(*volume_percent, *muted))
            }
            _ => None,
        };
        let same_text = matches!(
            (&self.view, &view),
            (
                DisplayView::Active { title: a, artist: b, .. },
                DisplayView::Active { title: c, artist: d, .. },
            ) if (a, b) == (c, d)
        );
        // The volume stays up when the track changes under it.
        let stays = matches!(view, DisplayView::Active { .. });
        self.volume = self.volume.take().filter(|_| stays);
        let resumes = self.visible_from(now);
        let elapsed = if same_text {
            resumes.saturating_duration_since(self.started)
        } else {
            Duration::ZERO
        };
        if let Some(page) = volume {
            self.volume = Some((page, now + VOLUME_SHOWN));
        }
        let resumes = self.visible_from(now);
        self.started = resumes.checked_sub(elapsed).unwrap_or(resumes);
        self.scene = scene(&view);
        self.view = view;
        self.changed = now;
    }

    fn progress(&self) -> Option<Progress> {
        match self.view {
            DisplayView::Active { progress, .. } => progress,
            _ => None,
        }
    }

    /// When the scene is next in sight: now, or after the volume.
    fn visible_from(&self, now: Instant) -> Instant {
        self.volume
            .as_ref()
            .map_or(now, |(_, until)| now.max(*until))
    }

    /// Only the views that can stay for hours need protection; moving or
    /// dimming a code would only make it harder to scan.
    fn protected(&self) -> bool {
        matches!(self.view, DisplayView::Active { .. })
    }

    fn unchanged_minutes(&self, now: Instant) -> u32 {
        let unchanged = now.saturating_duration_since(self.changed);
        (unchanged.as_secs() / SHIFT_AFTER.as_secs()) as u32
    }

    pub fn frame(&self, now: Instant) -> Frame {
        if let Some((page, until)) = &self.volume
            && now < *until
        {
            return page.still.frame((0, 0), false);
        }
        let mut surface = self.scene.at(now.saturating_duration_since(self.started));
        if let Some(progress) = self.progress() {
            let done = progress.step(INNER_WIDTH as u32, now) as i32;
            surface.fill(MARGIN, PROGRESS_TOP, INNER_WIDTH, PROGRESS_HEIGHT, 3);
            surface.fill(MARGIN, PROGRESS_TOP, done, PROGRESS_HEIGHT, NORMAL);
        }
        if !self.protected() {
            return surface.frame((0, 0), false);
        }
        let minutes = self.unchanged_minutes(now);
        let shift = SHIFTS[minutes as usize % SHIFTS.len()];
        surface.frame(shift, minutes >= DIM_AFTER)
    }

    /// When the picture changes by itself.
    pub fn next_change(&self, now: Instant) -> Option<Instant> {
        if let Some((_, until)) = &self.volume
            && now < *until
        {
            return Some(*until);
        }
        if matches!(self.view, DisplayView::Standby) {
            return None;
        }
        let elapsed = now.saturating_duration_since(self.started);
        let scene = self
            .scene
            .next_change(elapsed)
            .map(|change| self.started + change);
        let shift = self
            .protected()
            .then(|| self.changed + SHIFT_AFTER * (self.unchanged_minutes(now) + 1));
        let other = scene.into_iter().chain(shift).min();
        let progress = self
            .progress()
            .and_then(|progress| progress.next_step(INNER_WIDTH as u32, now))
            .filter(|next| other.is_none_or(|other| *next + PROGRESS_WAITS < other));
        progress.or(other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active(title: &str, artist: &str, volume_percent: u8) -> DisplayView {
        DisplayView::Active {
            source: "Internet Radio".into(),
            title: title.into(),
            artist: artist.into(),
            volume_percent,
            muted: false,
            status: PlaybackStatus::Playing,
            progress: None,
        }
    }

    /// Something that has been playing since `since`.
    fn track(title: &str, since: Instant) -> DisplayView {
        let mut view = active(title, "", 30);
        if let DisplayView::Active { progress, .. } = &mut view {
            *progress = Some(Progress {
                position: Duration::ZERO,
                since,
                moving: true,
                length: Duration::from_secs(224),
            });
        }
        view
    }

    /// The columns that are lit in any of the rows.
    fn lit(frame: &Frame, rows: std::ops::Range<usize>) -> Vec<usize> {
        let bytes = frame.bytes();
        (0..128)
            .filter(|x| {
                rows.clone().any(|y| {
                    let pair = bytes[y * 64 + x / 2];
                    (if x % 2 == 0 { pair >> 4 } else { pair & 0xf }) != 0
                })
            })
            .collect()
    }

    const LONG: &str = "ROCK ANTENNE Classic Perlen";
    const MILLISECOND: Duration = Duration::from_millis(1);

    #[test]
    fn short_text_is_centred_and_keeps_still_for_a_minute() {
        let now = Instant::now();
        let player = Player::new(active("SWR3", "", 30), now);
        let columns = lit(&player.frame(now), 25..60);
        let (left, right) = (columns[0], 127 - columns[columns.len() - 1]);
        assert!(left.abs_diff(right) <= 2, "{left} {right}");
        assert_eq!(player.next_change(now), Some(now + SHIFT_AFTER));
    }

    #[test]
    fn the_wifi_texts_fit_without_scrolling() {
        for page in [
            wifi_menu(WifiSetupMethod::Network),
            wifi_menu(WifiSetupMethod::EasyConnect),
        ] {
            assert!(page.strips.is_empty());
        }
        for view in [
            WifiSetupView::EasyConnect { uri: "x".into() },
            WifiSetupView::JoinNetwork { code: "x".into() },
            WifiSetupView::OpenApp { url: "x".into() },
        ] {
            let Scene::Code { hint, .. } = wifi_scene(&view) else {
                panic!("no code for {view:?}");
            };
            assert!(hint.strips.is_empty(), "{view:?}");
        }
    }

    #[test]
    fn no_text_reaches_the_edges() {
        let now = Instant::now();
        let views = [
            active(LONG, "An artist with quite a long name", 30),
            DisplayView::Splash,
            DisplayView::Starting,
            DisplayView::BluetoothPairingReady,
            DisplayView::BluetoothPairing {
                passkey: "888888".into(),
            },
            DisplayView::Confirm {
                name: "The laptop in the kitchen".into(),
                code: "888888".into(),
            },
            DisplayView::Degraded {
                subsystem: "Bluetooth".into(),
                detail: "service unavailable for now".into(),
            },
            DisplayView::WifiSetup(WifiSetupView::Menu {
                selected: WifiSetupMethod::EasyConnect,
            }),
            DisplayView::WifiSetup(WifiSetupView::JoinNetwork { code: "x".into() }),
            DisplayView::WifiSetup(WifiSetupView::OpenApp { url: "x".into() }),
            DisplayView::WifiSetup(WifiSetupView::EasyConnect { uri: "x".into() }),
        ];
        for view in views {
            let player = Player::new(view, now);
            for milliseconds in [0, 2500, 6000] {
                let columns = lit(&player.frame(now + MILLISECOND * milliseconds), 0..96);
                assert!(columns[0] >= 8 && columns[columns.len() - 1] < 120);
            }
        }
    }

    #[test]
    fn long_text_rests_scrolls_twice_and_rests_again() {
        let start = Instant::now();
        let player = Player::new(active(LONG, "", 30), start);
        let rest = player.frame(start);
        let mut now = start;
        let mut steps = 0;
        let mut back = 0;
        while let Some(next) = player.next_change(now)
            && next < start + SHIFT_AFTER
        {
            assert!(next > now);
            assert_eq!(
                player.frame(next.checked_sub(MILLISECOND).unwrap()),
                player.frame(now)
            );
            now = next;
            steps += 1;
            back += u32::from(player.frame(now) == rest);
        }
        let width = LARGE.width(LONG) + SCROLL_GAP;
        assert_eq!(steps, width * 2);
        assert_eq!(back, 2);
        assert_eq!(now, start + (SCROLL_REST + SCROLL_STEP * width as u32) * 2);
    }

    #[test]
    fn two_long_lines_move_in_step_in_both_rounds() {
        let start = Instant::now();
        let artist = "An artist with quite a long name";
        let both = Player::new(active(LONG, artist, 30), start);
        let title = Player::new(active(LONG, "x", 30), start);
        let round = SCROLL_REST + SCROLL_STEP * (LARGE.width(LONG) + SCROLL_GAP) as u32;
        assert!(MEDIUM.width(artist) < LARGE.width(LONG));
        let mut now = start;
        while let Some(next) = both.next_change(now)
            && next < start + round * 2
        {
            // One beat for both: never a picture between two steps.
            assert_eq!(title.next_change(now), Some(next));
            now = next;
        }
        for elapsed in [Duration::ZERO, SCROLL_REST + SCROLL_STEP * 40] {
            assert_eq!(
                both.frame(start + elapsed),
                both.frame(start + round + elapsed)
            );
        }
    }

    #[test]
    fn the_volume_covers_the_title_and_scrolling_goes_on_after_it() {
        let start = Instant::now();
        let mut player = Player::new(active(LONG, "", 30), start);
        let at = start + MILLISECOND * 3000;
        let title = player.frame(at);
        player.set_view(active(LONG, "", 32), at);
        let volume = player.frame(at);
        assert_ne!(volume, title);
        // Another turn keeps it up from then on.
        let later = at + MILLISECOND * 1500;
        player.set_view(active(LONG, "", 34), later);
        assert_ne!(player.frame(later), volume);
        assert_eq!(player.next_change(later), Some(later + VOLUME_SHOWN));
        assert_eq!(player.frame(later + VOLUME_SHOWN), title);
    }

    #[test]
    fn a_new_title_starts_from_its_beginning_and_a_pause_does_not() {
        let start = Instant::now();
        let mut player = Player::new(active(LONG, "", 30), start);
        let at = start + MILLISECOND * 3000;
        let DisplayView::Active {
            source,
            title,
            artist,
            volume_percent,
            muted,
            ..
        } = active(LONG, "", 30)
        else {
            unreachable!()
        };
        let before = lit(&player.frame(at), 25..60);
        player.set_view(
            DisplayView::Active {
                source,
                title,
                artist,
                volume_percent,
                muted,
                status: PlaybackStatus::Paused,
                progress: None,
            },
            at,
        );
        assert_eq!(lit(&player.frame(at), 25..60), before);
        let other = "Another title that is too long";
        player.set_view(active(other, "", 30), at);
        assert_eq!(
            player.frame(at),
            Player::new(active(other, "", 30), at).frame(at)
        );
    }

    #[test]
    fn an_unchanged_picture_moves_and_dims_until_something_happens() {
        let start = Instant::now();
        let mut player = Player::new(active("SWR3", "", 30), start);
        let fresh = player.frame(start);
        let brightest = |frame: &Frame| frame.bytes().iter().map(|pair| pair & 0xf).max();
        let moved = player.frame(start + SHIFT_AFTER);
        assert_ne!(moved, fresh);
        assert_eq!(brightest(&moved), Some(15));
        let dimmed = start + SHIFT_AFTER * 8;
        assert_eq!(brightest(&player.frame(dimmed)), Some(9));
        player.set_view(active("SWR3", "", 31), dimmed);
        assert_eq!(player.frame(dimmed + VOLUME_SHOWN), fresh);
    }

    /// The length of the bright part of the progress bar.
    fn bar(frame: &Frame) -> usize {
        let row = &frame.bytes()[PROGRESS_TOP as usize * 64..][..64];
        row.iter()
            .flat_map(|pair| [pair >> 4, pair & 0xf])
            .filter(|level| *level == NORMAL)
            .count()
    }

    #[test]
    fn the_bar_grows_by_a_pixel_at_a_time() {
        let start = Instant::now();
        let player = Player::new(track("Song", start), start);
        assert_eq!(bar(&player.frame(start)), 0);
        let mut now = start;
        for length in 1..30 {
            now = player.next_change(now).unwrap();
            assert_eq!(bar(&player.frame(now)), length);
        }
        assert!(now.duration_since(start).abs_diff(Duration::from_secs(58)) < MILLISECOND);
        // A bar needs nothing below it, and nothing without a length has one.
        assert_eq!(
            bar(&Player::new(active("SWR3", "", 30), start).frame(now)),
            0
        );
    }

    #[test]
    fn the_bar_keeps_out_of_the_beat_of_scrolling_text() {
        let start = Instant::now();
        let plain = Player::new(active(LONG, "", 30), start);
        let player = Player::new(track(LONG, start), start);
        let mut now = start + SCROLL_REST;
        for _ in 0..200 {
            let next = player.next_change(now).unwrap();
            assert_eq!(plain.next_change(now), Some(next));
            now = next;
        }
        assert_eq!(bar(&player.frame(now)), 4);
    }

    #[test]
    fn a_jump_moves_the_bar_and_leaves_the_text_and_the_dimming() {
        let start = Instant::now();
        let mut player = Player::new(track(LONG, start), start);
        let at = start + SHIFT_AFTER * DIM_AFTER;
        let before = player.frame(at);
        let earlier = at.checked_sub(Duration::from_secs(100)).unwrap();
        player.set_view(track(LONG, earlier), at);
        let after = player.frame(at);
        assert_ne!(after, before);
        assert_eq!(lit(&after, 0..80), lit(&before, 0..80));
        let brightest = |frame: &Frame| frame.bytes().iter().map(|pair| pair & 0xf).max();
        assert_eq!(brightest(&after), Some(9), "still dimmed");
    }

    #[test]
    fn wifi_codes_can_be_scanned_off_the_display() {
        let uri = "DPP:C:81/6;V:2;K:MDkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDIgAC\
                   uXsrbJKkbVFzN2vzMCqGMZN6cYJ6dJ3nUqYV9k3l0rY=;;";
        let join = "WIFI:T:WPA;S:libretouch-setup;P:abcdefgh23;;";
        let app = "http://192.0.2.1";
        for (view, text) in [
            (WifiSetupView::EasyConnect { uri: uri.into() }, uri),
            (WifiSetupView::JoinNetwork { code: join.into() }, join),
            (WifiSetupView::OpenApp { url: app.into() }, app),
        ] {
            let now = Instant::now();
            let player = Player::new(DisplayView::WifiSetup(view), now);
            let code = player.next_change(now).unwrap();
            assert_eq!(code, now + HINT_SHOWN);
            assert_eq!(player.next_change(code), Some(code + CODE_SHOWN));
            let frame = player.frame(code);
            // A camera's view: enlarged, with the dark surroundings.
            let (zoom, border) = (4, 40);
            let (width, height) = (DISPLAY_WIDTH as usize, DISPLAY_HEIGHT as usize);
            let mut image = rqrr::PreparedImage::prepare_from_greyscale(
                width * zoom + 2 * border,
                height * zoom + 2 * border,
                |x, y| {
                    let (Some(x), Some(y)) = (x.checked_sub(border), y.checked_sub(border)) else {
                        return 0;
                    };
                    let (x, y) = (x / zoom, y / zoom);
                    if x >= width || y >= height {
                        return 0;
                    }
                    let pair = frame.bytes()[y * width / 2 + x / 2];
                    (if x % 2 == 0 { pair >> 4 } else { pair & 0xf }) * 17
                },
            );
            let grids = image.detect_grids();
            assert_eq!(grids.len(), 1, "{text}");
            assert_eq!(grids[0].decode().unwrap().1, text);
        }
    }
}
