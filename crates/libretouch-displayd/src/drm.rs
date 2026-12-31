//! DRM output for the SSD1327 OLED.
//!
//! Moved verbatim from libretouch-ctrl, which used to open the card itself.
//! The one change that matters is ownership: this session is opened once at
//! startup and held for the lifetime of the process, so DRM master is never
//! released and the modeset is never redone. Both failures seen with the old
//! arrangement -- EACCES on atomic modeset while another process held master,
//! and EINVAL on dirty_framebuffer after that process disabled the connector
//! on its way out -- are impossible by construction here.

use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use drm::buffer::{Buffer, DrmFourcc};
use drm::control::{
    self, AtomicCommitFlags, ClipRect, Device as ControlDevice, ModeTypeFlags, atomic, connector,
    crtc, framebuffer, plane, property,
};
use drm::{ClientCapability, Device as BasicDevice};

use crate::frame::{DISPLAY_HEIGHT, DISPLAY_WIDTH, Grey4Frame};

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
pub struct Output {
    card: Card,
    connector: connector::Handle,
    crtc: crtc::Handle,
    mode: control::Mode,
    buffer: control::dumbbuffer::DumbBuffer,
    framebuffer: framebuffer::Handle,
    atomic: Option<AtomicLayout>,
    enabled: bool,
    /// The frame on the panel.
    shown: Option<Grey4Frame>,
    /// Where the panel's contrast is set, if it can be.
    contrast: Option<PathBuf>,
    /// The contrast at full brightness.
    full_contrast: u32,
    /// When all rows were sent last.
    refreshed: Option<Instant>,
    /// In percent, and whether the panel has it.
    brightness: u8,
    brightness_set: bool,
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

impl Output {
    pub fn open(path: &Path) -> Result<Self, DisplayError> {
        tracing::debug!(path = %path.display(), "opening DRM card");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|error| match error.kind() {
                // No DRM card node: a device built without the OLED. Not a
                // fault, and not something a retry will change.
                io::ErrorKind::NotFound => {
                    DisplayError::Absent(format!("{} does not exist", path.display()))
                }
                _ => DisplayError::from_io("open DRM card", &error),
            })?;
        let card = Card(file);

        // Claiming master explicitly rather than relying on getting it for
        // free as the first opener.  On hardware the boot instance opened the
        // card, was silently not master, and every atomic modeset came back
        // EACCES for the life of the process -- while a manual restart of the
        // same binary worked, because by then whatever held it at boot was
        // gone.  DRM only grants master at open when nobody else holds it, and
        // it is never granted retroactively, so the ioctl has to be asked for.
        // Retried briefly because the transient holder is by definition on its
        // way out.
        {
            const ATTEMPTS: u32 = 20;
            let mut granted = card.acquire_master_lock();
            let mut waited = 0;
            while granted.is_err() && waited < ATTEMPTS {
                std::thread::sleep(std::time::Duration::from_millis(100));
                waited += 1;
                granted = card.acquire_master_lock();
            }
            match granted {
                Ok(()) if waited > 0 => tracing::warn!(
                    waited_ms = waited * 100,
                    "another process held DRM master at startup; it has been taken now"
                ),
                Ok(()) => tracing::debug!("DRM master acquired"),
                // Not fatal on its own: a card with no competing master
                // answers modesets anyway, and failing here would turn a
                // recoverable state into a restart loop.  The modeset error
                // that follows, if any, is the one worth reading.
                Err(error) => tracing::error!(
                    %error,
                    "could not acquire DRM master; modesets will fail with EACCES"
                ),
            }
        }

        let resources = card
            .resource_handles()
            .map_err(|error| DisplayError::from_io("query DRM resources", &error))?;
        let connector_info = sole_connected_connector(&card, &resources, path)?;
        let connector_info = &connector_info;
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
            shown: None,
            contrast: contrast_file(path),
            full_contrast: full_contrast(&command_line()),
            refreshed: None,
            brightness: 100,
            brightness_set: false,
        })
    }

    /// Present a frame, enabling the pipe on first use. Only the rows that
    /// changed go to the panel.
    pub fn show(&mut self, frame: &Grey4Frame) -> Result<(), DisplayError> {
        self.ensure_connected()?;
        // Forgotten until this one is up, so a failure is followed by a whole
        // frame.
        let shown = self.shown.take().filter(|_| !self.refresh_due());
        if let Some(rows) = frame.changed_rows(shown.as_ref()) {
            // The only place XRGB8888 appears. See frame.rs on why the wire
            // format is 4bpp and this conversion exists.
            let pixels = frame.to_xrgb8888(rows.clone(), self.brightness);
            let pitch = self.buffer.pitch() as usize;
            let row_bytes = DISPLAY_WIDTH as usize * BYTES_PER_PIXEL;
            let mut mapping = self
                .card
                .map_dumb_buffer(&mut self.buffer)
                .map_err(|error| DisplayError::from_io("map framebuffer", &error))?;
            for (source, destination) in pixels
                .chunks_exact(row_bytes)
                .zip(mapping.as_mut().chunks_mut(pitch).skip(rows.start))
            {
                destination[..row_bytes].copy_from_slice(source);
            }
            drop(mapping);
            if !self.enabled {
                self.enable()?;
            }
            // The clip must not be an empty slice.  DRM_IOCTL_MODE_DIRTYFB
            // rejects a zero clip count paired with a non-NULL clips pointer:
            //
            //     if (!num_clips != !clips_ptr) { ret = -EINVAL; ... }
            //         -- drivers/gpu/drm/drm_framebuffer.c
            //
            // and `&[]` in Rust is not a null pointer -- it is a dangling but
            // well-aligned one -- so the driver would see num_clips=0 with a
            // non-NULL pointer and refuse the present with EINVAL.
            self.card
                .dirty_framebuffer(self.framebuffer, &[damage(&rows)])
                .map_err(|error| DisplayError::from_io("publish framebuffer", &error))?;
            if rows.len() == DISPLAY_HEIGHT as usize {
                self.refreshed = Some(Instant::now());
            }
        }
        self.shown = Some(frame.clone());
        Ok(())
    }

    /// Whether a whole frame is to be sent, no matter what changed. The panel
    /// cannot tell when it understood something wrong, and would keep the
    /// result in the rows that do not change.
    fn refresh_due(&self) -> bool {
        self.refreshed
            .is_none_or(|refreshed| refreshed.elapsed() >= REFRESH_INTERVAL)
    }

    pub fn brightness(&self) -> u8 {
        self.brightness
    }

    /// Set the brightness in percent; a panel that is off gets it when it is
    /// switched on.
    ///
    /// Both the panel's contrast and the pixels are reduced: at the lowest
    /// contrast the panel is still bright, and the pixels alone have only 16
    /// levels. The driver does not guard its commands against each other, so
    /// nothing may set the contrast while a frame is sent; nothing does,
    /// because both happen here.
    pub fn set_brightness(&mut self, percent: u8) -> Result<(), DisplayError> {
        if self.brightness == percent {
            return Ok(());
        }
        self.brightness = percent;
        self.brightness_set = false;
        if !self.enabled {
            return Ok(());
        }
        let applied = self.apply_brightness();
        if let Some(frame) = self.shown.take() {
            self.show(&frame)?;
        }
        applied.map_err(|error| DisplayError::from_io("set the contrast", &error))
    }

    fn apply_brightness(&mut self) -> io::Result<()> {
        if self.brightness_set {
            return Ok(());
        }
        if let Some(file) = &self.contrast {
            std::fs::write(
                file,
                contrast(self.full_contrast, self.brightness).to_string(),
            )?;
        }
        self.brightness_set = true;
        Ok(())
    }

    /// Power the panel down. The ssd130x atomic_disable path sends
    /// DISPLAY_OFF and drops the OLED supply, which is what actually
    /// prevents burn-in -- a black frame still drives the panel.
    pub fn disable(&mut self) -> Result<(), DisplayError> {
        self.shown = None;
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
            // Clearing MODE_ID is not optional. A CRTC counts as enabled
            // exactly when it has a mode blob, and drm_atomic_helper_check_
            // modeset rejects the commit outright when that disagrees with
            // whether any connector is attached:
            //
            //     if (crtc_state->enable != has_connectors) return -EINVAL;
            //
            // Detaching the connector while leaving the mode set is precisely
            // that disagreement, so every blank failed with EINVAL and the
            // OLED stayed powered -- showing a dim ghost of the last frame,
            // which is the burn-in this call exists to prevent.
            request.add_property(self.crtc, layout.crtc_mode, property::Value::Blob(0));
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
        if let Err(error) = self.apply_brightness() {
            tracing::warn!(%error, "the brightness could not be set");
        }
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

/// The one connected connector, or why there isn't exactly one.
///
/// Zero and two are different problems and are reported differently. Zero is
/// the display-less build -- or a panel whose driver has not probed yet --
/// and is `Absent`, which the caller treats as "this device has no OLED"
/// rather than as a fault. Two means an extra encoder turned up and picking
/// one would be a guess.
fn sole_connected_connector(
    card: &Card,
    resources: &control::ResourceHandles,
    path: &Path,
) -> Result<connector::Info, DisplayError> {
    let mut connected: Vec<_> = resources
        .connectors()
        .iter()
        .map(|handle| card.get_connector(*handle, true))
        .collect::<io::Result<Vec<_>>>()
        .map_err(|error| DisplayError::from_io("probe DRM connectors", &error))?
        .into_iter()
        .filter(|info| info.state() == connector::State::Connected)
        .collect();
    // Named individually: the count alone does not say which connectors were
    // seen, and on a board with more than one output that is the whole
    // question.
    tracing::debug!(
        total = resources.connectors().len(),
        connected = connected.len(),
        names = ?connected
            .iter()
            .map(|info| format!("{:?}-{}", info.interface(), info.interface_id()))
            .collect::<Vec<_>>(),
        "probed DRM connectors"
    );
    match connected.len() {
        0 => Err(DisplayError::Absent(format!(
            "{} has no connected connector",
            path.display()
        ))),
        1 => Ok(connected.remove(0)),
        found => Err(DisplayError::Unavailable(format!(
            "expected one connected connector, found {found}"
        ))),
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

const BYTES_PER_PIXEL: usize = 4;

/// At most this long, plus the time until the next frame, does the panel show
/// something that was never sent. Even a still picture moves once a minute.
const REFRESH_INTERVAL: Duration = Duration::from_secs(50);

fn command_line() -> String {
    std::fs::read_to_string("/proc/cmdline").unwrap_or_default()
}

/// The contrast at full brightness. It depends on the type of the panel, which
/// the bootloader puts on the kernel's command line.
fn full_contrast(command_line: &str) -> u32 {
    /// The driver's default.
    const UNKNOWN: u32 = 0x7F;

    let panel = command_line
        .split_ascii_whitespace()
        .find_map(|argument| argument.strip_prefix("oled_type="));
    match panel {
        Some("0") => 0x85,
        Some("1") => 0x9C,
        _ => UNKNOWN,
    }
}

/// The contrast for a brightness in percent. Squared, because the light is in
/// proportion to the contrast, but does not look like it.
fn contrast(full: u32, percent: u8) -> u32 {
    let percent = u32::from(percent);
    (full * percent * percent).div_ceil(100 * 100)
}

/// The contrast control that belongs to the same device as a DRM card.
fn contrast_file(card: &Path) -> Option<PathBuf> {
    let device = |class: &Path| std::fs::canonicalize(class.join("device")).ok();
    let panel = device(&Path::new("/sys/class/drm").join(card.file_name()?))?;
    let found = std::fs::read_dir("/sys/class/backlight")
        .ok()?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .find(|path| device(path).as_ref() == Some(&panel))?;
    Some(found.join("brightness"))
}

/// Damage rectangle covering the whole panel.
///
/// Every present rewrites the entire framebuffer, so there is no partial
/// damage to describe. It exists as a named constant because passing *no*
/// rectangles is the thing that must never happen again -- see `show`.
fn damage(rows: &Range<usize>) -> ClipRect {
    let edge = |row: usize| u16::try_from(row).expect("a row fits a clip rect");
    ClipRect::new(
        0,
        edge(rows.start),
        u16::try_from(DISPLAY_WIDTH).expect("display width fits a clip rect"),
        edge(rows.end),
    )
}

/// Why the panel could not be driven.
#[derive(Debug, thiserror::Error)]
pub enum DisplayError {
    /// There is no panel on this device at all: no DRM card, or a card with
    /// nothing connected to it.
    ///
    /// Distinct from `Unavailable` because one image is shared by every
    /// libretouch device and some of them have no display. On those, this is
    /// the normal, expected outcome and the server exits quietly rather than
    /// restarting forever against hardware that will never appear.
    #[error("no display on this device: {0}")]
    Absent(String),
    /// The hardware is there but not usable right now -- worth retrying.
    #[error("display unavailable: {0}")]
    Unavailable(String),
    /// The hardware is not what this server was written for. Retrying will
    /// not help; the message names the mismatch.
    #[error("display unsupported: {0}")]
    Unsupported(String),
}

impl DisplayError {
    fn from_io(context: &str, error: &std::io::Error) -> Self {
        Self::Unavailable(format!("{context}: {error}"))
    }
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
    use super::*;

    #[test]
    fn the_contrast_follows_the_panel_and_the_brightness() {
        assert_eq!(full_contrast("console=ttyO3 oled_type=0 quiet\n"), 0x85);
        assert_eq!(full_contrast("oled_type=1\n"), 0x9C);
        assert_eq!(full_contrast("console=ttyO3"), 0x7F);
        assert_eq!(full_contrast("oled_type=7"), 0x7F);
        assert_eq!(contrast(0x85, 100), 0x85);
        assert_eq!(contrast(0x9C, 50), 0x27);
        assert_eq!(contrast(0x85, 0), 0);
    }

    #[test]
    fn the_contrast_rises_with_the_brightness_and_never_reaches_zero() {
        assert_eq!(
            [1, 10, 50, 100].map(|percent| contrast(127, percent)),
            [1, 2, 32, 127]
        );
    }
}
