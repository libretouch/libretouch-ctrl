use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const MAX_IDENTIFIER_BYTES: usize = 512;
pub const MAX_LABEL_BYTES: usize = 128;
pub const MAX_ADDRESS_BYTES: usize = 2048;

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct OperationId(pub u64);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum OperatingMode {
    Starting,
    Active,
    EnteringStandby {
        operation: OperationId,
    },
    Standby,
    LeavingStandby {
        operation: OperationId,
        cause: WakeCause,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum WakeCause {
    PowerButton,
    Api,
    Source,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum PlaybackStatus {
    #[default]
    Stopped,
    Playing,
    Paused,
    Buffering,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TrackMetadata {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    /// The radio station that plays this; `None` while the title is the
    /// station itself.
    pub station: Option<String>,
    pub art_url: Option<String>,
    pub duration: Option<Duration>,
    pub track_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlaybackMirror {
    pub connected: bool,
    pub suspended: bool,
    pub status: PlaybackStatus,
    pub active_source: Option<String>,
    /// The name of every source, by its id.
    pub available_sources: std::collections::BTreeMap<String, String>,
    pub volume: f64,
    pub muted: bool,
    pub metadata: TrackMetadata,
    pub position: Option<PositionAnchor>,
}

impl PlaybackMirror {
    pub fn normalize(&mut self) {
        self.volume = if self.volume.is_finite() {
            self.volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.active_source = self
            .active_source
            .take()
            .filter(|source| !source.trim().is_empty());
        self.available_sources
            .retain(|source, _| !source.trim().is_empty());
    }

    /// Change the status at `now`. The position stands still unless playing.
    pub fn set_status(&mut self, status: PlaybackStatus, now: Duration) {
        if let Some(anchor) = self.position {
            self.position = Some(PositionAnchor {
                position: anchor.at(now, self.status),
                observed_at: now,
            });
        }
        self.status = status;
    }

    /// Note that playback is at `position` at `now`. Returns whether that is
    /// news, or just where it had to be by then.
    pub fn observe_position(&mut self, position: Duration, now: Duration) -> bool {
        const TOLERANCE: Duration = Duration::from_millis(750);
        if self
            .position
            .is_some_and(|anchor| anchor.at(now, self.status).abs_diff(position) <= TOLERANCE)
        {
            return false;
        }
        self.position = Some(PositionAnchor {
            position,
            observed_at: now,
        });
        true
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PositionAnchor {
    pub position: Duration,
    /// Monotonic time since the daemon's process-local epoch.
    pub observed_at: Duration,
}

impl PositionAnchor {
    /// The position at `now`, if the status has been the same since.
    #[must_use]
    pub fn at(self, now: Duration, status: PlaybackStatus) -> Duration {
        if status == PlaybackStatus::Playing {
            self.position + now.saturating_sub(self.observed_at)
        } else {
            self.position
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum AmplifierState {
    #[default]
    Unknown,
    Active,
    Standby,
    Fault,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum DisplayState {
    #[default]
    Unknown,
    Visible,
    Blank,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    pub source_id: String,
    pub item_id: String,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    /// The address of a cover or logo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artwork: Option<String>,
}

impl Preset {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        valid_bounded(&self.source_id, MAX_IDENTIFIER_BYTES)
            && valid_bounded(&self.item_id, MAX_IDENTIFIER_BYTES)
            && self
                .title
                .as_ref()
                .is_none_or(|value| value.len() <= MAX_LABEL_BYTES)
            && self
                .subtitle
                .as_ref()
                .is_none_or(|value| value.len() <= MAX_LABEL_BYTES)
            && self
                .artwork
                .as_ref()
                .is_none_or(|value| value.len() <= MAX_ADDRESS_BYTES)
    }
}

fn valid_bounded(value: &str, maximum: usize) -> bool {
    !value.trim().is_empty() && value.len() <= maximum
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub enum Subsystem {
    Batahola,
    Bluetooth,
    Input,
    Amplifier,
    AmplifierFault,
    Display,
    Persistence,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DegradedReason {
    pub code: String,
    pub detail: String,
}

impl DegradedReason {
    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self {
            code: "unavailable".into(),
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct PairingCode(String);

impl PairingCode {
    #[must_use]
    pub fn new(value: String) -> Option<Self> {
        (value.len() == 6 && value.bytes().all(|byte| byte.is_ascii_digit())).then_some(Self(value))
    }

    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for PairingCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PairingCode([REDACTED])")
    }
}

fn default_pairing_code() -> PairingCode {
    PairingCode("000000".into())
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BluetoothPairingSession {
    pub operation: OperationId,
    #[serde(skip_serializing, default = "default_pairing_code")]
    pub passkey: PairingCode,
}

/// How a phone hands over the Wi-Fi credentials.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum WifiSetupMethod {
    /// Wi-Fi Easy Connect: the phone scans the device's public key and sends
    /// the credentials encrypted to it.
    EasyConnect,
    /// The device opens a network of its own, with a password made for the
    /// occasion, and the phone uses the browser app there.
    Network,
}

/// What the display shows while Wi-Fi is being set up.
#[derive(Clone, Eq, PartialEq)]
pub enum WifiSetupView {
    /// The choice between the two ways.
    Menu {
        selected: WifiSetupMethod,
    },
    Starting,
    /// The Easy Connect code.
    EasyConnect {
        uri: String,
    },
    /// The code that joins the setup network; it carries the password.
    JoinNetwork {
        code: String,
    },
    /// A phone has joined: the address of the browser app.
    OpenApp {
        url: String,
    },
    Connecting,
    Connected {
        ssid: String,
    },
    Failed {
        reason: String,
    },
}

impl std::fmt::Debug for WifiSetupView {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The join code contains the password.
        formatter.write_str(match self {
            Self::Menu { .. } => "Menu",
            Self::Starting => "Starting",
            Self::EasyConnect { .. } => "EasyConnect",
            Self::JoinNetwork { .. } => "JoinNetwork([REDACTED])",
            Self::OpenApp { .. } => "OpenApp",
            Self::Connecting => "Connecting",
            Self::Connected { .. } => "Connected",
            Self::Failed { .. } => "Failed",
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WifiSetupSession {
    pub operation: OperationId,
    /// `None` while the menu is shown.
    pub method: Option<WifiSetupMethod>,
    pub view: WifiSetupView,
}

/// A request waiting for the person at the device; see
/// [`crate::Command::RequestConfirmation`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ConfirmationSession {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing, default = "default_pairing_code")]
    pub code: PairingCode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ConfirmationOutcome {
    Confirmed,
    Rejected,
    Expired,
}

impl ConfirmationOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Rejected => "rejected",
            Self::Expired => "expired",
        }
    }
}

pub const MAX_DEVICE_NAME_BYTES: usize = 64;

/// The time without playback after which the device enters standby, in
/// seconds. Zero means never.
pub const STANDBY_AFTER_SECONDS: std::ops::RangeInclusive<u32> = 60..=86_400;

#[must_use]
pub fn is_valid_standby_after(seconds: u32) -> bool {
    seconds == 0 || STANDBY_AFTER_SECONDS.contains(&seconds)
}

/// A Bluetooth device that is paired with this one.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BluetoothDevice {
    pub address: String,
    pub name: String,
    pub connected: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceState {
    pub revision: u64,
    pub operating_mode: OperatingMode,
    pub playback: PlaybackMirror,
    pub amplifier: AmplifierState,
    pub amplifier_fault_asserted: bool,
    pub display: DisplayState,
    pub presets: [Option<Preset>; 6],
    /// The user-visible name; `None` until one is set.
    pub device_name: Option<String>,
    /// Seconds without playback before standby, zero for never; `None` until
    /// one is set, which leaves it to the configuration.
    pub standby_after: Option<u32>,
    pub night: crate::NightMode,
    /// How far into the night it is, in percent; `None` until the clock was
    /// read.
    pub night_level: Option<u8>,
    pub confirmation: Option<ConfirmationSession>,
    #[serde(skip_serializing, default)]
    pub bluetooth_pairing: Option<BluetoothPairingSession>,
    #[serde(skip_serializing, default)]
    pub bluetooth_pairing_window: Option<OperationId>,
    #[serde(skip)]
    pub bluetooth_devices: Vec<BluetoothDevice>,
    /// Addresses of the devices that stay connected in standby.
    #[serde(skip)]
    pub bluetooth_stays: BTreeSet<String>,
    #[serde(skip)]
    pub wifi_setup: Option<WifiSetupSession>,
    pub degraded: BTreeMap<Subsystem, DegradedReason>,
    pub idle_generation: u64,
    pub idle_armed: bool,
    pub next_operation: u64,
    #[serde(skip)]
    pub suspend_command_complete: Option<OperationId>,
    #[serde(skip)]
    pub resume_command_complete: Option<OperationId>,
    /// Someone switched the device on again while it was still entering standby.
    #[serde(skip)]
    pub wake_when_standby: Option<WakeCause>,
    #[serde(skip)]
    pub pending_amplifier: Option<(OperationId, bool)>,
    #[serde(skip)]
    pub amplifier_output_state: AmplifierState,
    #[serde(skip)]
    pub pending_volume: Option<(Option<String>, f64)>,
    /// Set by [`crate::Event::ShutdownRequested`]; blocks every wake.
    #[serde(skip)]
    pub shutting_down: bool,
}

impl Default for DeviceState {
    fn default() -> Self {
        Self {
            revision: 0,
            operating_mode: OperatingMode::Starting,
            playback: PlaybackMirror::default(),
            amplifier: AmplifierState::Unknown,
            amplifier_fault_asserted: false,
            display: DisplayState::Unknown,
            presets: std::array::from_fn(|_| None),
            device_name: None,
            standby_after: None,
            night: crate::NightMode::default(),
            night_level: None,
            confirmation: None,
            bluetooth_pairing: None,
            bluetooth_pairing_window: None,
            bluetooth_devices: Vec::new(),
            bluetooth_stays: BTreeSet::new(),
            wifi_setup: None,
            degraded: BTreeMap::new(),
            idle_generation: 0,
            idle_armed: false,
            next_operation: 1,
            suspend_command_complete: None,
            resume_command_complete: None,
            wake_when_standby: None,
            pending_amplifier: None,
            amplifier_output_state: AmplifierState::Unknown,
            pending_volume: None,
            shutting_down: false,
        }
    }
}

impl DeviceState {
    pub fn allocate_operation(&mut self) -> OperationId {
        let operation = OperationId(self.next_operation);
        self.next_operation = self.next_operation.wrapping_add(1).max(1);
        operation
    }
}
