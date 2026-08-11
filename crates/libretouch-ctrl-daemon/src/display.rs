use std::fs::File;
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use drm::buffer::{Buffer, DrmFourcc};
use drm::control::{
    self, AtomicCommitFlags, Device as ControlDevice, ModeTypeFlags, atomic, connector, crtc,
    framebuffer, plane, property,
};
use drm::{ClientCapability, Device as BasicDevice};
use embedded_graphics::Drawable;
use embedded_graphics::geometry::{OriginDimensions, Point, Size};
use embedded_graphics::mono_font::{MonoTextStyle, ascii::FONT_6X10};
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::{DrawTarget, Pixel};
use embedded_graphics::text::{Baseline, Text};
use libretouch_ctrl_core::{DeviceState, EffectError, Event, OperatingMode, PlaybackStatus};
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
    Pairing {
        code: String,
        fingerprint: String,
    },
    Degraded {
        subsystem: String,
        detail: String,
    },
}

impl DisplayView {
    #[must_use]
    pub fn from_state(state: &DeviceState) -> Self {
        if let Some(pairing) = &state.pairing
            && !pairing.certificate_fingerprint.is_empty()
        {
            return Self::Pairing {
                code: pairing.code.expose().into(),
                fingerprint: pairing.certificate_fingerprint.clone(),
            };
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
        let lines = view_lines(view);
        for (row, line) in lines.iter().enumerate() {
            let point = Point::new(3, 3 + i32::try_from(row).unwrap_or_default() * 14);
            let _ = Text::with_baseline(line, point, style, Baseline::Top).draw(target);
        }
    }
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
        DisplayView::Pairing { code, fingerprint } => std::iter::once("PAIR DEVICE".into())
            .chain(std::iter::once(format!("CODE {code}")))
            .chain(
                fingerprint
                    .as_bytes()
                    .chunks(16)
                    .map(|chunk| String::from_utf8_lossy(chunk).into_owned()),
            )
            .take(6)
            .collect(),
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
    #[error("display is busy: {0}")]
    Busy(String),
    #[error("unsupported display: {0}")]
    Unsupported(String),
}

impl DisplayError {
    fn from_io(context: &str, error: &io::Error) -> Self {
        match error.raw_os_error() {
            Some(13 | 16) => Self::Busy(format!("{context}: {error}")),
            _ => Self::Unavailable(format!("{context}: {error}")),
        }
    }
}

fn effect_error(error: &DisplayError) -> EffectError {
    let code = match error {
        DisplayError::Unavailable(_) => "unavailable",
        DisplayError::Busy(_) => "busy",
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
    config: DisplayConfig,
    receiver: watch::Receiver<Option<DeviceState>>,
    coordinator: CoordinatorHandle,
) -> tokio::task::JoinHandle<()> {
    tracing::info!(
        device = %config.device.display(),
        splash_seconds = config.splash_seconds,
        "display worker starting"
    );
    let port: Box<dyn DisplayPort> = Box::new(DrmDisplay::new(config.device));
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
            Err(error) => tracing::error!(
                %error,
                "splash could not be shown; the panel is unlikely to show anything later either"
            ),
        }
        tokio::time::sleep(splash).await;
        tracing::debug!("splash finished, following device state");
    }

    let mut backoff = initial_backoff;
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
                tracing::warn!(revision, %error, backoff_ms = backoff.as_millis(), "present failed");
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

#[derive(Debug)]
struct Card(File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl BasicDevice for Card {}
impl ControlDevice for Card {}

#[derive(Debug)]
struct DrmDisplay {
    path: PathBuf,
    session: Option<DrmSession>,
}

impl DrmDisplay {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            session: None,
        }
    }
}

#[async_trait]
impl DisplayPort for DrmDisplay {
    async fn show(&mut self, frame: Frame) -> Result<(), DisplayError> {
        let path = self.path.clone();
        let mut session = self.session.take();
        let (returned, result) = tokio::task::spawn_blocking(move || {
            if session.is_none() {
                match DrmSession::open(&path) {
                    Ok(opened) => session = Some(opened),
                    Err(error) => return (None, Err(error)),
                }
            }
            let result = session
                .as_mut()
                .expect("session was initialized")
                .show(&frame);
            if result.is_err() {
                (None, result)
            } else {
                (session, result)
            }
        })
        .await
        .map_err(|error| DisplayError::Unavailable(format!("DRM worker failed: {error}")))?;
        self.session = returned;
        result
    }

    async fn blank(&mut self) -> Result<(), DisplayError> {
        let path = self.path.clone();
        let mut session = self.session.take();
        let (returned, result) = tokio::task::spawn_blocking(move || {
            if session.is_none() {
                match DrmSession::open(&path) {
                    Ok(opened) => session = Some(opened),
                    Err(error) => return (None, Err(error)),
                }
            }
            let result = session.as_mut().expect("session was initialized").blank();
            if result.is_err() {
                (None, result)
            } else {
                (session, result)
            }
        })
        .await
        .map_err(|error| DisplayError::Unavailable(format!("DRM worker failed: {error}")))?;
        self.session = returned;
        result
    }
}

#[derive(Debug)]
struct DrmSession {
    card: Card,
    connector: connector::Handle,
    crtc: crtc::Handle,
    mode: control::Mode,
    buffer: control::dumbbuffer::DumbBuffer,
    framebuffer: framebuffer::Handle,
    atomic: Option<AtomicLayout>,
    enabled: bool,
}

#[derive(Debug)]
struct AtomicLayout {
    plane: plane::Handle,
    connector_crtc: property::Handle,
    crtc_mode: property::Handle,
    crtc_active: property::Handle,
    plane_fb: property::Handle,
    plane_crtc: property::Handle,
    src_x: property::Handle,
    src_y: property::Handle,
    src_w: property::Handle,
    src_h: property::Handle,
    crtc_x: property::Handle,
    crtc_y: property::Handle,
    crtc_w: property::Handle,
    crtc_h: property::Handle,
    mode_blob: u64,
}

impl DrmSession {
    fn open(path: &Path) -> Result<Self, DisplayError> {
        tracing::debug!(path = %path.display(), "opening DRM card");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|error| DisplayError::from_io("open DRM card", &error))?;
        let card = Card(file);
        let resources = card
            .resource_handles()
            .map_err(|error| DisplayError::from_io("query DRM resources", &error))?;
        let connector_info: Vec<_> = resources
            .connectors()
            .iter()
            .map(|handle| card.get_connector(*handle, true))
            .collect::<io::Result<_>>()
            .map_err(|error| DisplayError::from_io("probe DRM connectors", &error))?;
        let connected: Vec<_> = connector_info
            .into_iter()
            .filter(|info| info.state() == connector::State::Connected)
            .collect();
        // Named individually: "found 0" and "found 2" have completely
        // different causes (panel not probed vs. an extra encoder showing up),
        // and the count alone does not say which connectors were seen.
        tracing::debug!(
            total = resources.connectors().len(),
            connected = connected.len(),
            names = ?connected
                .iter()
                .map(|info| format!("{:?}-{}", info.interface(), info.interface_id()))
                .collect::<Vec<_>>(),
            "probed DRM connectors"
        );
        if connected.len() != 1 {
            return Err(DisplayError::Unavailable(format!(
                "expected one connected connector, found {}",
                connected.len()
            )));
        }
        let connector_info = &connected[0];
        let mode = connector_info
            .modes()
            .iter()
            .find(|mode| mode.mode_type().contains(ModeTypeFlags::PREFERRED))
            .or_else(|| connector_info.modes().first())
            .copied()
            .ok_or_else(|| DisplayError::Unavailable("connected connector has no mode".into()))?;
        let supported_size = (
            u16::try_from(DISPLAY_WIDTH).expect("display width fits a DRM mode"),
            u16::try_from(DISPLAY_HEIGHT).expect("display height fits a DRM mode"),
        );
        if mode.size() != supported_size {
            return Err(DisplayError::Unsupported(format!(
                "mode {}x{} is not the supported {}x{} OLED mode",
                mode.size().0,
                mode.size().1,
                DISPLAY_WIDTH,
                DISPLAY_HEIGHT
            )));
        }
        let selected_crtc = select_crtc(&card, &resources, connector_info)?;
        let mut buffer = card
            .create_dumb_buffer((DISPLAY_WIDTH, DISPLAY_HEIGHT), DrmFourcc::Xrgb8888, 32)
            .map_err(|error| DisplayError::from_io("create XRGB dumb buffer", &error))?;
        card.map_dumb_buffer(&mut buffer)
            .map_err(|error| DisplayError::from_io("map XRGB dumb buffer", &error))?
            .as_mut()
            .fill(0);
        let framebuffer = card
            .add_framebuffer(&buffer, 24, 32)
            .map_err(|error| DisplayError::from_io("create framebuffer", &error))?;
        let atomic = prepare_atomic(
            &card,
            &resources,
            connector_info.handle(),
            selected_crtc,
            mode,
        )
        .ok();
        tracing::info!(
            path = %path.display(),
            mode = format!("{}x{}", mode.size().0, mode.size().1),
            atomic = atomic.is_some(),
            "DRM display ready"
        );
        Ok(Self {
            card,
            connector: connector_info.handle(),
            crtc: selected_crtc,
            mode,
            buffer,
            framebuffer,
            atomic,
            enabled: false,
        })
    }

    fn show(&mut self, frame: &Frame) -> Result<(), DisplayError> {
        self.ensure_connected()?;
        if frame.width != DISPLAY_WIDTH
            || frame.height != DISPLAY_HEIGHT
            || frame.pixels.len()
                != DISPLAY_WIDTH as usize * DISPLAY_HEIGHT as usize * BYTES_PER_PIXEL
        {
            return Err(DisplayError::Unsupported(
                "invalid XRGB frame geometry".into(),
            ));
        }
        let pitch = self.buffer.pitch() as usize;
        let row_bytes = DISPLAY_WIDTH as usize * BYTES_PER_PIXEL;
        let mut mapping = self
            .card
            .map_dumb_buffer(&mut self.buffer)
            .map_err(|error| DisplayError::from_io("map framebuffer", &error))?;
        for (source, destination) in frame
            .pixels
            .chunks_exact(row_bytes)
            .zip(mapping.as_mut().chunks_mut(pitch))
        {
            destination[..row_bytes].copy_from_slice(source);
        }
        drop(mapping);
        if !self.enabled {
            self.enable()?;
        }
        self.card
            .dirty_framebuffer(self.framebuffer, &[])
            .map_err(|error| DisplayError::from_io("publish framebuffer", &error))?;
        Ok(())
    }

    fn blank(&mut self) -> Result<(), DisplayError> {
        self.ensure_connected()?;
        if let Some(layout) = &self.atomic {
            let mut request = atomic::AtomicModeReq::new();
            request.add_property(
                layout.plane,
                layout.plane_fb,
                property::Value::Framebuffer(None),
            );
            request.add_property(layout.plane, layout.plane_crtc, property::Value::CRTC(None));
            request.add_property(
                self.connector,
                layout.connector_crtc,
                property::Value::CRTC(None),
            );
            request.add_property(
                self.crtc,
                layout.crtc_active,
                property::Value::Boolean(false),
            );
            self.card
                .atomic_commit(AtomicCommitFlags::ALLOW_MODESET, request)
                .map_err(|error| DisplayError::from_io("atomic blank", &error))?;
        } else {
            self.card
                .set_crtc(self.crtc, None, (0, 0), &[], None)
                .map_err(|error| DisplayError::from_io("blank CRTC", &error))?;
        }
        self.enabled = false;
        Ok(())
    }

    fn enable(&mut self) -> Result<(), DisplayError> {
        if let Some(layout) = &self.atomic {
            let mut request = atomic::AtomicModeReq::new();
            request.add_property(
                self.connector,
                layout.connector_crtc,
                property::Value::CRTC(Some(self.crtc)),
            );
            request.add_property(
                self.crtc,
                layout.crtc_mode,
                property::Value::Blob(layout.mode_blob),
            );
            request.add_property(
                self.crtc,
                layout.crtc_active,
                property::Value::Boolean(true),
            );
            request.add_property(
                layout.plane,
                layout.plane_fb,
                property::Value::Framebuffer(Some(self.framebuffer)),
            );
            request.add_property(
                layout.plane,
                layout.plane_crtc,
                property::Value::CRTC(Some(self.crtc)),
            );
            for (property, value) in [
                (layout.src_x, property::Value::UnsignedRange(0)),
                (layout.src_y, property::Value::UnsignedRange(0)),
                (
                    layout.src_w,
                    property::Value::UnsignedRange(u64::from(DISPLAY_WIDTH) << 16),
                ),
                (
                    layout.src_h,
                    property::Value::UnsignedRange(u64::from(DISPLAY_HEIGHT) << 16),
                ),
                (layout.crtc_x, property::Value::SignedRange(0)),
                (layout.crtc_y, property::Value::SignedRange(0)),
                (
                    layout.crtc_w,
                    property::Value::UnsignedRange(u64::from(DISPLAY_WIDTH)),
                ),
                (
                    layout.crtc_h,
                    property::Value::UnsignedRange(u64::from(DISPLAY_HEIGHT)),
                ),
            ] {
                request.add_property(layout.plane, property, value);
            }
            self.card
                .atomic_commit(AtomicCommitFlags::ALLOW_MODESET, request)
                .map_err(|error| DisplayError::from_io("atomic modeset", &error))?;
        } else {
            self.card
                .set_crtc(
                    self.crtc,
                    Some(self.framebuffer),
                    (0, 0),
                    &[self.connector],
                    Some(self.mode),
                )
                .map_err(|error| DisplayError::from_io("legacy modeset", &error))?;
        }
        self.enabled = true;
        Ok(())
    }

    fn ensure_connected(&self) -> Result<(), DisplayError> {
        let connector = self
            .card
            .get_connector(self.connector, false)
            .map_err(|error| DisplayError::from_io("refresh connector", &error))?;
        if connector.state() != connector::State::Connected {
            return Err(DisplayError::Unavailable("DRM connector was lost".into()));
        }
        Ok(())
    }
}

fn select_crtc(
    card: &Card,
    resources: &control::ResourceHandles,
    connector: &connector::Info,
) -> Result<crtc::Handle, DisplayError> {
    if let Some(handle) = connector.current_encoder()
        && let Ok(encoder) = card.get_encoder(handle)
        && let Some(handle) = encoder.crtc()
    {
        return Ok(handle);
    }
    connector
        .encoders()
        .iter()
        .filter_map(|handle| card.get_encoder(*handle).ok())
        .flat_map(|encoder| resources.filter_crtcs(encoder.possible_crtcs()))
        .next()
        .ok_or_else(|| DisplayError::Unavailable("connector has no compatible CRTC".into()))
}

fn prepare_atomic(
    card: &Card,
    resources: &control::ResourceHandles,
    connector: connector::Handle,
    crtc: crtc::Handle,
    mode: control::Mode,
) -> Result<AtomicLayout, DisplayError> {
    card.set_client_capability(ClientCapability::UniversalPlanes, true)
        .map_err(|error| DisplayError::from_io("enable universal planes", &error))?;
    card.set_client_capability(ClientCapability::Atomic, true)
        .map_err(|error| DisplayError::from_io("enable atomic modesetting", &error))?;
    let planes = card
        .plane_handles()
        .map_err(|error| DisplayError::from_io("list DRM planes", &error))?;
    let plane = planes
        .into_iter()
        .filter_map(|handle| card.get_plane(handle).ok().map(|info| (handle, info)))
        .filter(|(_, info)| {
            resources
                .filter_crtcs(info.possible_crtcs())
                .contains(&crtc)
                && info.formats().contains(&(DrmFourcc::Xrgb8888 as u32))
        })
        .find(|(handle, _)| plane_is_primary(card, *handle))
        .map(|(handle, _)| handle)
        .ok_or_else(|| DisplayError::Unsupported("no primary XRGB8888 plane".into()))?;
    let connector_properties = properties(card, connector)?;
    let crtc_properties = properties(card, crtc)?;
    let plane_properties = properties(card, plane)?;
    let mode_blob = card
        .create_property_blob(&mode)
        .map_err(|error| DisplayError::from_io("create mode property", &error))?
        .as_blob()
        .ok_or_else(|| DisplayError::Unsupported("mode property is not a blob".into()))?;
    Ok(AtomicLayout {
        plane,
        connector_crtc: required_property(&connector_properties, "CRTC_ID")?,
        crtc_mode: required_property(&crtc_properties, "MODE_ID")?,
        crtc_active: required_property(&crtc_properties, "ACTIVE")?,
        plane_fb: required_property(&plane_properties, "FB_ID")?,
        plane_crtc: required_property(&plane_properties, "CRTC_ID")?,
        src_x: required_property(&plane_properties, "SRC_X")?,
        src_y: required_property(&plane_properties, "SRC_Y")?,
        src_w: required_property(&plane_properties, "SRC_W")?,
        src_h: required_property(&plane_properties, "SRC_H")?,
        crtc_x: required_property(&plane_properties, "CRTC_X")?,
        crtc_y: required_property(&plane_properties, "CRTC_Y")?,
        crtc_w: required_property(&plane_properties, "CRTC_W")?,
        crtc_h: required_property(&plane_properties, "CRTC_H")?,
        mode_blob,
    })
}

fn properties<T: control::ResourceHandle>(
    card: &Card,
    resource: T,
) -> Result<std::collections::HashMap<String, property::Info>, DisplayError> {
    card.get_properties(resource)
        .and_then(|values| values.as_hashmap(card))
        .map_err(|error| DisplayError::from_io("read atomic properties", &error))
}

fn required_property(
    properties: &std::collections::HashMap<String, property::Info>,
    name: &str,
) -> Result<property::Handle, DisplayError> {
    properties
        .get(name)
        .map(property::Info::handle)
        .ok_or_else(|| DisplayError::Unsupported(format!("missing atomic property {name}")))
}

fn plane_is_primary(card: &Card, plane: plane::Handle) -> bool {
    properties(card, plane).is_ok_and(|properties| {
        properties.get("type").is_some_and(|property| {
            card.get_properties(plane).is_ok_and(|values| {
                values
                    .iter()
                    .find(|(handle, _)| **handle == property.handle())
                    .is_some_and(|(_, value)| {
                        *value == u64::from(control::PlaneType::Primary as u32)
                    })
            })
        })
    })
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
        state.pairing = Some(libretouch_ctrl_core::ApiPairingSession {
            operation: libretouch_ctrl_core::OperationId(9),
            code: libretouch_ctrl_core::PairingCode::new("123456".into()).unwrap(),
            certificate_fingerprint: "AABBCCDDEEFF00112233445566778899".into(),
        });
        assert_eq!(
            view_lines(&DisplayView::from_state(&state)),
            vec![
                "PAIR DEVICE",
                "CODE 123456",
                "AABBCCDDEEFF0011",
                "2233445566778899"
            ]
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
        let error = effect_error(&DisplayError::Busy("master held by splash".into()));
        assert_eq!(error.code, "busy");
        let status = AdapterStatus::Unavailable(error);
        assert!(matches!(status, AdapterStatus::Unavailable(_)));
    }
}
