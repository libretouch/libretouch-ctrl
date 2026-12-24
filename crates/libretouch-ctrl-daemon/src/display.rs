use std::time::Duration;

use async_trait::async_trait;
use embedded_graphics::Drawable;
use embedded_graphics::geometry::{OriginDimensions, Point, Size};
use embedded_graphics::mono_font::{
    MonoTextStyle,
    ascii::{FONT_5X8, FONT_6X10},
};
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::{DrawTarget, Pixel};
use embedded_graphics::text::{Baseline, Text};
use libretouch_ctrl_core::{
    DeviceState, EffectError, Event, OperatingMode, PlaybackStatus, WifiSetupView,
};
use qrcodegen::{QrCode, QrCodeEcc};
use thiserror::Error;
use tokio::sync::watch;

use crate::config::DisplayConfig;
use crate::coordinator::CoordinatorHandle;

pub const DISPLAY_WIDTH: u32 = 128;
pub const DISPLAY_HEIGHT: u32 = 96;
const BYTES_PER_PIXEL: usize = 4;
const MAX_TEXT_COLUMNS: usize = 20;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DisplayView {
    /// Shown once at startup, for `display.splash_seconds`, before any state
    /// is rendered.  Not reachable from `DeviceState` -- it is deliberately
    /// outside the state machine so it appears even when the device boots
    /// straight into standby and every state-driven view would be blank.
    Splash,
    Starting,
    Active {
        source: String,
        title: String,
        artist: String,
        volume_percent: u8,
        muted: bool,
        status: PlaybackStatus,
    },
    Standby,
    BluetoothPairing {
        passkey: String,
    },
    BluetoothPairingReady,
    WifiSetup(WifiSetupView),
    Confirm {
        name: String,
        code: String,
    },
    Degraded {
        subsystem: String,
        detail: String,
    },
}

impl DisplayView {
    #[must_use]
    pub fn from_state(state: &DeviceState) -> Self {
        if let Some(confirmation) = &state.confirmation {
            return Self::Confirm {
                name: confirmation.name.clone(),
                code: confirmation.code.expose().into(),
            };
        }
        if let Some(setup) = &state.wifi_setup {
            return Self::WifiSetup(setup.view.clone());
        }
        if let Some(pairing) = &state.bluetooth_pairing {
            return Self::BluetoothPairing {
                passkey: pairing.passkey.expose().into(),
            };
        }
        if state.bluetooth_pairing_window.is_some() {
            return Self::BluetoothPairingReady;
        }
        match state.operating_mode {
            OperatingMode::Starting => return Self::Starting,
            OperatingMode::Standby => return Self::Standby,
            _ => {}
        }
        if let Some((subsystem, reason)) = state.degraded.iter().next() {
            return Self::Degraded {
                subsystem: format!("{subsystem:?}"),
                detail: reason.detail.clone(),
            };
        }
        Self::Active {
            source: state
                .playback
                .active_source
                .clone()
                .unwrap_or_else(|| "No source".into()),
            title: state
                .playback
                .metadata
                .title
                .clone()
                .unwrap_or_else(|| "No title".into()),
            artist: state.playback.metadata.artist.clone().unwrap_or_default(),
            volume_percent: volume_percent(state.playback.volume),
            muted: state.playback.muted,
            status: state.playback.status,
        }
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn volume_percent(volume: f64) -> u8 {
    // The core normalizes volume, and this clamp proves the rounded value is 0..=100.
    (volume.clamp(0.0, 1.0) * 100.0).round() as u8
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// XRGB8888 pixels in native little-endian byte order (B, G, R, X).
    pub pixels: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PixelSurface {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl PixelSurface {
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize * BYTES_PER_PIXEL],
        }
    }

    #[must_use]
    pub fn into_frame(self) -> Frame {
        Frame {
            width: self.width,
            height: self.height,
            pixels: self.pixels,
        }
    }
}

impl OriginDimensions for PixelSurface {
    fn size(&self) -> Size {
        Size::new(self.width, self.height)
    }
}

impl DrawTarget for PixelSurface {
    type Color = BinaryColor;
    type Error = std::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(point, color) in pixels {
            let (Ok(x), Ok(y)) = (u32::try_from(point.x), u32::try_from(point.y)) else {
                continue;
            };
            if x >= self.width || y >= self.height {
                continue;
            }
            let offset = (y as usize * self.width as usize + x as usize) * BYTES_PER_PIXEL;
            let value = if color == BinaryColor::On { 0xff } else { 0x00 };
            self.pixels[offset..offset + 3].fill(value);
            self.pixels[offset + 3] = 0;
        }
        Ok(())
    }
}

pub trait Renderer: Send + 'static {
    fn render(&mut self, view: &DisplayView, target: &mut PixelSurface);
}

#[derive(Debug, Default)]
pub struct BasicRenderer;

impl Renderer for BasicRenderer {
    fn render(&mut self, view: &DisplayView, target: &mut PixelSurface) {
        target.pixels.fill(0);
        let style = MonoTextStyle::new(&FONT_6X10, BinaryColor::On);
        if let DisplayView::WifiSetup(view) = view
            && let Some((code, caption)) = wifi_code(view)
            && draw_code(target, code).is_ok()
        {
            let style = MonoTextStyle::new(&FONT_5X8, BinaryColor::On);
            for (row, line) in caption.iter().enumerate() {
                let point = Point::new(
                    CAPTION_LEFT,
                    4 + i32::try_from(row).unwrap_or_default() * 10,
                );
                let _ = Text::with_baseline(line, point, style, Baseline::Top).draw(target);
            }
            return;
        }
        let lines = view_lines(view);
        for (row, line) in lines.iter().enumerate() {
            let point = Point::new(3, 3 + i32::try_from(row).unwrap_or_default() * 14);
            let _ = Text::with_baseline(line, point, style, Baseline::Top).draw(target);
        }
    }
}

/// The square at the left of the display that a code fills, and where the
/// caption next to it starts: six columns of the small font.
const CODE_SIZE: i32 = 96;
const CAPTION_LEFT: i32 = 98;

/// What to scan at this step, with a caption of up to nine lines.
fn wifi_code(view: &WifiSetupView) -> Option<(&str, [&'static str; 9])> {
    match view {
        WifiSetupView::EasyConnect { uri } => Some((
            uri,
            [
                "WI-FI", "", "Scan", "to add", "device", "", "AUX:", "other", "way",
            ],
        )),
        WifiSetupView::JoinNetwork { code } => Some((
            code,
            [
                "WI-FI", "", "1.Scan", "to", "join", "", "AUX:", "other", "way",
            ],
        )),
        WifiSetupView::OpenApp { url } => Some((
            url,
            ["WI-FI", "", "2.Scan", "to", "open", "app", "", "", ""],
        )),
        _ => None,
    }
}

/// Draw a QR code as large as fits, dark on a lit square: many scanners do
/// not read inverted ones.
fn draw_code(target: &mut PixelSurface, text: &str) -> Result<(), qrcodegen::DataTooLong> {
    let code = QrCode::encode_text(text, QrCodeEcc::Low)?;
    let size = code.size();
    // Two modules of margin at least; the standard's four would halve the
    // module size of the longer codes.
    let scale = CODE_SIZE / (size + 4);
    if scale == 0 {
        return Err(qrcodegen::DataTooLong::SegmentTooLong);
    }
    let margin = (CODE_SIZE - size * scale) / 2;
    let pixels = (0..CODE_SIZE * CODE_SIZE).map(|index| {
        let (x, y) = (index % CODE_SIZE, index / CODE_SIZE);
        let dark = code.get_module(
            (x - margin).div_euclid(scale),
            (y - margin).div_euclid(scale),
        );
        Pixel(Point::new(x, y), BinaryColor::from(!dark))
    });
    let _ = target.draw_iter(pixels);
    Ok(())
}

fn view_lines(view: &DisplayView) -> Vec<String> {
    match view {
        // The version is here because this frame is the one thing guaranteed
        // to be drawn: if you can read it, the SPI panel, DRM device, mode
        // set and renderer all work, and you know which build is running
        // without shell access.
        DisplayView::Splash => vec![
            "libretouch".into(),
            String::new(),
            format!("v{}", env!("CARGO_PKG_VERSION")),
        ],
        DisplayView::Starting => vec!["libretouch".into(), "Starting...".into()],
        DisplayView::Standby => Vec::new(),
        DisplayView::BluetoothPairing { passkey } => vec![
            "BLUETOOTH PAIR".into(),
            String::new(),
            format!("CODE {passkey}"),
            String::new(),
            "Confirm on phone".into(),
        ],
        DisplayView::Confirm { name, code } => vec![
            "CONNECT".into(),
            name.chars().take(16).collect(),
            format!("CODE {code}"),
            String::new(),
            "AUX: allow".into(),
            "POWER: deny".into(),
        ],
        DisplayView::WifiSetup(view) => {
            let (text, detail) = match view {
                WifiSetupView::Connecting => ("Connecting...", ""),
                WifiSetupView::Connected { ssid } => ("Connected to", ssid.as_str()),
                WifiSetupView::Failed { reason } => ("Failed", reason.as_str()),
                _ => ("Starting...", ""),
            };
            vec![
                "WI-FI SETUP".into(),
                String::new(),
                text.into(),
                ellipsize(detail, MAX_TEXT_COLUMNS),
            ]
        }
        DisplayView::BluetoothPairingReady => vec![
            "BLUETOOTH PAIR".into(),
            String::new(),
            "Ready to pair".into(),
            String::new(),
            "60 seconds".into(),
        ],
        DisplayView::Active {
            source,
            title,
            artist,
            volume_percent,
            muted,
            status,
        } => {
            let marker = match status {
                PlaybackStatus::Playing => '>',
                PlaybackStatus::Paused => '|',
                PlaybackStatus::Buffering => '~',
                PlaybackStatus::Stopped => 'o',
            };
            let volume = if *muted {
                "MUTE".into()
            } else {
                format!("VOL {volume_percent:3}%")
            };
            vec![
                ellipsize(&format!("{marker} {source}"), MAX_TEXT_COLUMNS),
                ellipsize(title, MAX_TEXT_COLUMNS),
                ellipsize(artist, MAX_TEXT_COLUMNS),
                volume,
            ]
        }
        DisplayView::Degraded { subsystem, detail } => vec![
            "DEGRADED".into(),
            ellipsize(subsystem, MAX_TEXT_COLUMNS),
            ellipsize(detail, MAX_TEXT_COLUMNS),
        ],
    }
}

fn ellipsize(value: &str, columns: usize) -> String {
    let sanitized: String = value
        .chars()
        .map(|character| {
            if character.is_ascii() && !character.is_ascii_control() {
                character
            } else {
                '?'
            }
        })
        .collect();
    if sanitized.chars().count() <= columns {
        return sanitized;
    }
    sanitized
        .chars()
        .take(columns.saturating_sub(3))
        .chain("...".chars())
        .collect()
}

#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum DisplayError {
    #[error("display unavailable: {0}")]
    Unavailable(String),
    #[error("unsupported display: {0}")]
    Unsupported(String),
}

fn effect_error(error: &DisplayError) -> EffectError {
    let code = match error {
        DisplayError::Unavailable(_) => "unavailable",
        DisplayError::Unsupported(_) => "unsupported",
    };
    EffectError {
        code: code.into(),
        detail: error.to_string(),
    }
}

#[async_trait]
pub trait DisplayPort: Send + 'static {
    async fn show(&mut self, frame: Frame) -> Result<(), DisplayError>;
    async fn blank(&mut self) -> Result<(), DisplayError>;
}

#[derive(Clone, Debug)]
pub struct DisplayQueue {
    sender: watch::Sender<Option<DeviceState>>,
}

impl DisplayQueue {
    #[must_use]
    pub fn new() -> (Self, watch::Receiver<Option<DeviceState>>) {
        let (sender, receiver) = watch::channel(None);
        (Self { sender }, receiver)
    }

    pub fn enqueue(&self, state: DeviceState) {
        self.sender.send_replace(Some(state));
    }
}

pub fn spawn(
    config: &DisplayConfig,
    receiver: watch::Receiver<Option<DeviceState>>,
    coordinator: CoordinatorHandle,
) -> tokio::task::JoinHandle<()> {
    tracing::info!(
        splash_seconds = config.splash_seconds,
        reconnect_max_seconds = config.reconnect_max_seconds,
        "display worker starting"
    );
    // The panel belongs to libretouch-displayd; see displayd.rs on why this
    // daemon no longer opens the DRM card itself.
    let port: Box<dyn DisplayPort> = Box::new(crate::displayd::DisplaydPort::new());
    tokio::spawn(run_worker(
        port,
        BasicRenderer,
        receiver,
        coordinator,
        Duration::from_millis(config.reconnect_initial_milliseconds),
        Duration::from_secs(config.reconnect_max_seconds),
        Duration::from_secs(config.splash_seconds),
    ))
}

async fn run_worker<R: Renderer>(
    mut port: Box<dyn DisplayPort>,
    mut renderer: R,
    mut receiver: watch::Receiver<Option<DeviceState>>,
    coordinator: CoordinatorHandle,
    initial_backoff: Duration,
    max_backoff: Duration,
    splash: Duration,
) {
    // Drawn before the state loop is entered, so it does not compete with a
    // state frame and cannot be pre-empted by one arriving early.  Failure is
    // logged and otherwise ignored: a broken splash must not stop the device
    // from working.
    if !splash.is_zero() {
        let mut surface = PixelSurface::new(DISPLAY_WIDTH, DISPLAY_HEIGHT);
        renderer.render(&DisplayView::Splash, &mut surface);
        match port.show(surface.into_frame()).await {
            Ok(()) => tracing::info!(seconds = splash.as_secs(), "splash shown"),
            // Warn, not error: on a device built without an OLED the display
            // server exits at boot and every present fails for the life of the
            // system.  That is a supported configuration -- one image serves
            // display and display-less devices alike -- so it must not look
            // like a fault in the journal.
            Err(error) => tracing::warn!(
                %error,
                "splash could not be shown; either the display server is still \
                 starting or this device has no display"
            ),
        }
        tokio::time::sleep(splash).await;
        tracing::debug!("splash finished, following device state");
    }

    let mut backoff = initial_backoff;
    // Only the first failure of a run is worth a warning.  Without this a
    // display-less device logs one every `max_backoff` for as long as it is
    // powered on, which buries everything else in the journal.
    let mut failing = false;
    while receiver.changed().await.is_ok() {
        let mut pending = receiver.borrow_and_update().clone();
        while let Some(state) = pending.take() {
            let revision = state.revision;
            let view = DisplayView::from_state(&state);
            let blank = matches!(view, DisplayView::Standby);
            // A blank panel is a legitimate view, not a fault -- standby is
            // supposed to look like a dead screen.  Logged so the two cases
            // can be told apart from the journal alone.
            tracing::debug!(revision, blank, ?view, "presenting");
            let result = if blank {
                port.blank().await
            } else {
                let mut surface = PixelSurface::new(DISPLAY_WIDTH, DISPLAY_HEIGHT);
                renderer.render(&view, &mut surface);
                port.show(surface.into_frame()).await
            };
            let failed = result.is_err();
            if let Err(error) = &result {
                if failing {
                    tracing::debug!(revision, %error, backoff_ms = backoff.as_millis(), "present failed");
                } else {
                    tracing::warn!(
                        revision,
                        %error,
                        backoff_ms = backoff.as_millis(),
                        "present failed; further failures are logged at debug until one succeeds"
                    );
                    failing = true;
                }
            }
            if coordinator
                .send(Event::DisplayPresented {
                    revision,
                    blank,
                    result: result.map_err(|error| effect_error(&error)),
                })
                .await
                .is_err()
            {
                return;
            }
            if !failed {
                if failing {
                    tracing::info!(revision, "display recovered");
                    failing = false;
                }
                backoff = initial_backoff;
                break;
            }

            let delay = tokio::time::sleep(backoff);
            tokio::pin!(delay);
            loop {
                tokio::select! {
                    () = &mut delay => break,
                    changed = receiver.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let latest = receiver.borrow_and_update().clone();
                        pending.clone_from(&latest);
                    }
                }
            }
            if pending.is_none() {
                pending = Some(state);
            }
            backoff = backoff.saturating_mul(2).min(max_backoff);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use libretouch_ctrl_core::{
        AdapterStatus, DegradedReason, PlaybackMirror, Subsystem, TrackMetadata,
    };

    use super::*;
    use crate::ports::NoopPorts;

    fn hash(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
    }

    fn render(view: &DisplayView) -> Frame {
        let mut renderer = BasicRenderer;
        let mut surface = PixelSurface::new(DISPLAY_WIDTH, DISPLAY_HEIGHT);
        renderer.render(view, &mut surface);
        surface.into_frame()
    }

    #[test]
    fn golden_views_are_stable() {
        let views = [
            DisplayView::Starting,
            DisplayView::Active {
                source: "Cast".into(),
                title: "A deterministic title".into(),
                artist: "Artist".into(),
                volume_percent: 42,
                muted: false,
                status: PlaybackStatus::Playing,
            },
            DisplayView::Standby,
            DisplayView::Degraded {
                subsystem: "Batahola".into(),
                detail: "service unavailable".into(),
            },
        ];
        let hashes: Vec<_> = views
            .into_iter()
            .map(|view| hash(&render(&view).pixels))
            .collect();
        assert_eq!(
            hashes,
            vec![
                3_263_421_295_143_424_444,
                3_292_056_808_611_565_813,
                7_548_049_075_649_717_029,
                2_598_126_538_634_084_613,
            ]
        );
    }

    #[test]
    fn wifi_codes_can_be_scanned_off_the_display() {
        let uri = "DPP:C:81/6;V:2;K:MDkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDIgAC\
                   uXsrbJKkbVFzN2vzMCqGMZN6cYJ6dJ3nUqYV9k3l0rY=;;";
        for (view, text) in [
            (WifiSetupView::EasyConnect { uri: uri.into() }, uri),
            (
                WifiSetupView::JoinNetwork {
                    code: "WIFI:T:WPA;S:libretouch-setup;P:abcdefgh23;;".into(),
                },
                "WIFI:T:WPA;S:libretouch-setup;P:abcdefgh23;;",
            ),
            (
                WifiSetupView::OpenApp {
                    url: "https://192.168.234.1".into(),
                },
                "https://192.168.234.1",
            ),
        ] {
            let frame = render(&DisplayView::WifiSetup(view));
            // A camera's view: enlarged, with the dark surroundings.
            let (zoom, border) = (4, 40);
            let width = DISPLAY_WIDTH as usize;
            let mut image = rqrr::PreparedImage::prepare_from_greyscale(
                width * zoom + 2 * border,
                DISPLAY_HEIGHT as usize * zoom + 2 * border,
                |x, y| {
                    let (Some(x), Some(y)) = (x.checked_sub(border), y.checked_sub(border)) else {
                        return 0;
                    };
                    let (x, y) = (x / zoom, y / zoom);
                    if x >= width || y >= DISPLAY_HEIGHT as usize {
                        return 0;
                    }
                    frame.pixels[(y * width + x) * BYTES_PER_PIXEL]
                },
            );
            let grids = image.detect_grids();
            assert_eq!(grids.len(), 1, "{text}");
            assert_eq!(grids[0].decode().unwrap().1, text);
        }
    }

    #[test]
    fn view_normalizes_unicode_ellipsis_empty_metadata_and_volume() {
        assert_eq!(ellipsize("café", 20), "caf?");
        assert_eq!(
            ellipsize("123456789012345678901", 20),
            "12345678901234567..."
        );
        let mut state = DeviceState {
            operating_mode: OperatingMode::Active,
            playback: PlaybackMirror {
                connected: true,
                volume: 2.0,
                metadata: TrackMetadata::default(),
                ..PlaybackMirror::default()
            },
            ..DeviceState::default()
        };
        assert!(matches!(
            DisplayView::from_state(&state),
            DisplayView::Active { volume_percent: 100, title, artist, .. }
                if title == "No title" && artist.is_empty()
        ));
        state
            .degraded
            .insert(Subsystem::Amplifier, DegradedReason::unavailable("fault"));
        assert!(matches!(
            DisplayView::from_state(&state),
            DisplayView::Degraded { subsystem, .. } if subsystem == "Amplifier"
        ));
        state.confirmation = Some(libretouch_ctrl_core::ConfirmationSession {
            id: "e".into(),
            name: "Kitchen laptop".into(),
            code: libretouch_ctrl_core::PairingCode::new("123456".into()).unwrap(),
        });
        assert_eq!(
            view_lines(&DisplayView::from_state(&state)),
            vec![
                "CONNECT",
                "Kitchen laptop",
                "CODE 123456",
                "",
                "AUX: allow",
                "POWER: deny"
            ]
        );
        state.confirmation = None;
        state.bluetooth_pairing = Some(libretouch_ctrl_core::BluetoothPairingSession {
            operation: libretouch_ctrl_core::OperationId(10),
            passkey: libretouch_ctrl_core::PairingCode::new("654321".into()).unwrap(),
        });
        state.bluetooth_pairing_window = Some(libretouch_ctrl_core::OperationId(11));
        assert_eq!(
            view_lines(&DisplayView::from_state(&state)),
            vec!["BLUETOOTH PAIR", "", "CODE 654321", "", "Confirm on phone"]
        );
        state.bluetooth_pairing = None;
        assert_eq!(
            view_lines(&DisplayView::from_state(&state)),
            vec!["BLUETOOTH PAIR", "", "Ready to pair", "", "60 seconds"]
        );
    }

    #[derive(Clone, Debug, Default)]
    struct FakeDisplay {
        frames: Arc<Mutex<Vec<Frame>>>,
        blanks: Arc<Mutex<usize>>,
        results: Arc<Mutex<VecDeque<Result<(), DisplayError>>>>,
    }

    #[async_trait]
    impl DisplayPort for FakeDisplay {
        async fn show(&mut self, frame: Frame) -> Result<(), DisplayError> {
            self.frames.lock().unwrap().push(frame);
            self.results.lock().unwrap().pop_front().unwrap_or(Ok(()))
        }

        async fn blank(&mut self) -> Result<(), DisplayError> {
            *self.blanks.lock().unwrap() += 1;
            self.results.lock().unwrap().pop_front().unwrap_or(Ok(()))
        }
    }

    #[tokio::test]
    async fn splash_is_shown_before_any_state_and_survives_a_standby_boot() {
        // The case the splash exists for: the device comes up in standby, so
        // every state-driven view is blank. Without the splash the panel
        // would show nothing at all from boot onwards, which is exactly what
        // a dead display looks like.
        let fake = FakeDisplay::default();
        let observed = fake.clone();
        let (queue, receiver) = DisplayQueue::new();
        let (coordinator, coordinator_task) = crate::coordinator::spawn(
            16,
            libretouch_ctrl_core::Policy::default(),
            Arc::new(NoopPorts),
        );
        let worker = tokio::spawn(run_worker(
            Box::new(fake),
            BasicRenderer,
            receiver,
            coordinator.clone(),
            Duration::from_millis(1),
            Duration::from_millis(2),
            Duration::from_millis(20),
        ));

        queue.enqueue(DeviceState {
            revision: 1,
            operating_mode: OperatingMode::Standby,
            ..DeviceState::default()
        });

        // Still inside the splash window: the frame drawn is the splash, and
        // the standby blank has not been applied yet.
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(observed.frames.lock().unwrap().len(), 1);
        assert_eq!(*observed.blanks.lock().unwrap(), 0);

        // After it expires, normal state rendering resumes and standby blanks.
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(*observed.blanks.lock().unwrap(), 1);
        assert_eq!(observed.frames.lock().unwrap().len(), 1);

        drop(queue);
        worker.await.unwrap();
        coordinator.shutdown().await.unwrap();
        coordinator_task.await.unwrap();
    }

    #[tokio::test]
    async fn queue_coalesces_to_newest_revision_and_blanks_standby() {
        let fake = FakeDisplay::default();
        let observed = fake.clone();
        let (queue, receiver) = DisplayQueue::new();
        let (coordinator, coordinator_task) = crate::coordinator::spawn(
            16,
            libretouch_ctrl_core::Policy::default(),
            Arc::new(NoopPorts),
        );
        let worker = tokio::spawn(run_worker(
            Box::new(fake),
            BasicRenderer,
            receiver,
            coordinator.clone(),
            Duration::from_millis(1),
            Duration::from_millis(2),
            // No splash: these exercise the state loop, and a real splash
            // duration would only add dead time before the first frame.
            Duration::ZERO,
        ));
        for revision in 1..=3 {
            let state = DeviceState {
                revision,
                operating_mode: OperatingMode::Active,
                ..DeviceState::default()
            };
            queue.enqueue(state);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(observed.frames.lock().unwrap().len(), 1);

        let standby = DeviceState {
            revision: 4,
            operating_mode: OperatingMode::Standby,
            ..DeviceState::default()
        };
        queue.enqueue(standby);
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(*observed.blanks.lock().unwrap(), 1);

        drop(queue);
        worker.await.unwrap();
        coordinator.shutdown().await.unwrap();
        coordinator_task.await.unwrap();
    }

    #[tokio::test]
    async fn connector_loss_is_retried_with_the_same_latest_frame() {
        let fake = FakeDisplay::default();
        fake.results.lock().unwrap().extend([
            Err(DisplayError::Unavailable("connector lost".into())),
            Ok(()),
        ]);
        let observed = fake.clone();
        let (queue, receiver) = DisplayQueue::new();
        let (coordinator, coordinator_task) = crate::coordinator::spawn(
            16,
            libretouch_ctrl_core::Policy::default(),
            Arc::new(NoopPorts),
        );
        let worker = tokio::spawn(run_worker(
            Box::new(fake),
            BasicRenderer,
            receiver,
            coordinator.clone(),
            Duration::from_millis(1),
            Duration::from_millis(2),
            // No splash: these exercise the state loop, and a real splash
            // duration would only add dead time before the first frame.
            Duration::ZERO,
        ));
        queue.enqueue(DeviceState {
            revision: 1,
            operating_mode: OperatingMode::Active,
            ..DeviceState::default()
        });
        tokio::time::timeout(Duration::from_millis(100), async {
            loop {
                if observed.frames.lock().unwrap().len() == 2 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("display did not retry after connector loss");

        drop(queue);
        worker.await.unwrap();
        coordinator.shutdown().await.unwrap();
        coordinator_task.await.unwrap();
    }

    #[test]
    fn display_failure_maps_to_stable_status() {
        // `Busy` used to live here for DRM master contention with the boot
        // splash. That cannot happen now that libretouch-displayd owns the
        // panel for the lifetime of the system, so the remaining failure is
        // simply "the server is not reachable".
        let error = effect_error(&DisplayError::Unavailable("displayd not up".into()));
        assert_eq!(error.code, "unavailable");
        let status = AdapterStatus::Unavailable(error);
        assert!(matches!(status, AdapterStatus::Unavailable(_)));
    }
}
