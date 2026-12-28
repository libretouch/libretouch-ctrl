//! What the API needs from the two daemons behind it, as traits, and the
//! representations it returns.
//!
//! [`Device`] is libretouch-ctrl (operating mode, name, presets, Bluetooth
//! pairing window, confirmations at the device); [`Player`] is Batahola
//! (playback, volume, sound, sources). The D-Bus implementations are in
//! [`crate::bus`]; tests use the in-memory fakes in `fake`.
//!
//! Both report which resources changed as event names (see
//! [`crate::events`]), so the event stream never polls.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::broadcast;

/// Why a daemon call did not succeed.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum PortError {
    /// The daemon is not running or not reachable.
    #[error("unavailable: {0}")]
    Unavailable(String),
    /// The daemon rejected a value.
    #[error("invalid: {0}")]
    Invalid(String),
    #[error("not found")]
    NotFound,
    /// Something else is in progress (a pending confirmation).
    #[error("busy")]
    Busy,
    #[error("failed: {0}")]
    Failed(String),
}

pub type PortResult<T> = Result<T, PortError>;

/// Version of the REST API, also reported by `GET /api/v1/device`.
pub const API_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceView {
    pub name: String,
    pub product: String,
    pub variant: String,
    pub version: String,
    pub has_display: bool,
    pub api_version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Starting,
    Active,
    Standby,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PowerView {
    pub mode: Mode,
    /// Seconds without playback before standby; zero for never.
    pub standby_after_s: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NightView {
    pub enabled: bool,
    /// When it begins and ends, as `HH:MM` in the time zone.
    pub start: String,
    pub end: String,
    /// How many minutes it takes to fade in and out.
    pub fade_min: u16,
    /// The display's brightness, in percent of the usual one.
    pub brightness: u8,
    /// What full volume stands for, in percent.
    pub volume: u8,
    /// The IANA name; none counts as UTC.
    pub time_zone: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackStatus {
    Stopped,
    Playing,
    Paused,
    Buffering,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TrackView {
    /// Its id within the source. For a browsable source, what a preset and
    /// `POST .../items/play` take.
    pub id: Option<String>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    /// The radio station that plays this; `None` while the title is the
    /// station itself.
    pub station: Option<String>,
    /// A path on the device itself; see [`crate::artwork`].
    pub artwork_url: Option<String>,
    pub duration_ms: Option<u64>,
    pub live: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlaybackView {
    pub status: PlaybackStatus,
    /// The active source's id, if any.
    pub source: Option<String>,
    pub track: TrackView,
    pub position_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct VolumeView {
    /// 0 to 100.
    pub level: u8,
    pub muted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SoundView {
    /// 0 (flat) down to -9.
    pub bass: i32,
}

pub const BASS_MIN: i32 = -9;
pub const BASS_MAX: i32 = 0;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[allow(clippy::struct_excessive_bools)] // the API's flags, independent of each other
pub struct SourceView {
    pub id: String,
    pub name: String,
    /// What kind of thing it is, as a name of the freedesktop.org icon theme;
    /// `None` if the source does not say.
    pub icon: Option<String>,
    /// A logo for that kind; a path on the device itself, see
    /// [`crate::artwork`].
    pub artwork_url: Option<String>,
    pub active: bool,
    /// Whether it is there now. Activating one that is not connects to it
    /// first, which takes a few seconds and can fail.
    pub connected: bool,
    pub browsable: bool,
    pub searchable: bool,
    /// Whether it has a list the user can edit; see [`ItemView::writable`].
    pub editable: bool,
    /// Whether there is a next track to go to. Can change while it plays, at
    /// the end of a list.
    pub can_next: bool,
    pub can_previous: bool,
    pub can_seek: bool,
}

/// A browse or search result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ItemView {
    /// What `POST .../items/play` takes; absent for a container that cannot
    /// be played whole.
    pub id: Option<String>,
    pub title: String,
    pub subtitle: Option<String>,
    /// A path on the device itself; see [`crate::artwork`].
    pub artwork_url: Option<String>,
    /// The `path` to browse into, for a container.
    pub container_path: Option<String>,
    /// The address of the media, for an item the user can edit.
    pub url: Option<String>,
    /// A container items can be added to, or an item that can be changed and
    /// removed.
    pub writable: bool,
}

/// What to add to a list, or change in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemEdit {
    /// An item of the same source to copy; only when adding.
    pub item_id: Option<String>,
    pub title: Option<String>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Available,
    Unavailable,
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PresetView {
    pub slot: u8,
    pub source_id: Option<String>,
    pub item_id: Option<String>,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    /// A path on the device itself; see [`crate::artwork`].
    pub artwork_url: Option<String>,
    pub availability: Availability,
}

/// The presets, each with a picture: its own, or the logo of its source.
pub async fn presets(device: &dyn Device, player: &dyn Player) -> PortResult<Vec<PresetView>> {
    let mut presets = device.presets().await?;
    let bare = |preset: &PresetView| preset.source_id.is_some() && preset.artwork_url.is_none();
    if presets.iter().any(bare) {
        // Without the player there are no logos, but still presets.
        let sources = player.sources().await.unwrap_or_default();
        for preset in presets.iter_mut().filter(|preset| bare(preset)) {
            preset.artwork_url = sources
                .iter()
                .find(|source| Some(&source.id) == preset.source_id.as_ref())
                .and_then(|source| source.artwork_url.clone());
        }
    }
    Ok(presets)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BluetoothView {
    pub pairing: bool,
    pub devices: Vec<BluetoothDeviceView>,
}

/// A paired device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BluetoothDeviceView {
    pub address: String,
    pub name: String,
    pub connected: bool,
    /// Whether it stays connected in standby.
    pub stay_connected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WifiState {
    /// No Wi-Fi hardware, or it is not ready yet.
    Unavailable,
    Disconnected,
    Connecting,
    Connected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WifiView {
    pub state: WifiState,
    pub ssid: Option<String>,
    pub address: Option<String>,
    /// Two letters.
    pub country: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WifiNetworkView {
    pub ssid: String,
    /// In dBm; absent for a saved network that is out of range.
    pub signal: Option<i32>,
    /// `open`, `password` or `unsupported`.
    pub security: String,
    pub saved: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Play,
    Pause,
    Stop,
    Next,
    Previous,
}

impl Transport {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "play" => Self::Play,
            "pause" => Self::Pause,
            "stop" => Self::Stop,
            "next" => Self::Next,
            "previous" => Self::Previous,
            _ => return None,
        })
    }
}

/// An answer from the person at the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Confirmed,
    Rejected,
    Expired,
}

impl Outcome {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            libretouch_control_ipc::outcome::CONFIRMED => Self::Confirmed,
            libretouch_control_ipc::outcome::REJECTED => Self::Rejected,
            libretouch_control_ipc::outcome::EXPIRED => Self::Expired,
            _ => return None,
        })
    }
}

/// libretouch-ctrl.
#[async_trait]
pub trait Device: Send + Sync + 'static {
    async fn device(&self) -> PortResult<DeviceView>;
    async fn set_name(&self, name: &str) -> PortResult<()>;
    async fn power(&self) -> PortResult<PowerView>;
    async fn set_power(&self, mode: &Mode) -> PortResult<()>;
    async fn set_standby_after(&self, seconds: u32) -> PortResult<()>;
    async fn night(&self) -> PortResult<NightView>;
    async fn set_night(&self, night: NightView) -> PortResult<()>;
    async fn presets(&self) -> PortResult<Vec<PresetView>>;
    /// `artwork` is the original address of the picture, or empty.
    async fn assign_preset(
        &self,
        slot: u8,
        source_id: &str,
        item_id: &str,
        title: &str,
        subtitle: &str,
        artwork: &str,
    ) -> PortResult<()>;
    async fn clear_preset(&self, slot: u8) -> PortResult<()>;
    async fn swap_presets(&self, slot: u8, other: u8) -> PortResult<()>;
    async fn activate_preset(&self, slot: u8) -> PortResult<()>;
    async fn bluetooth(&self) -> PortResult<BluetoothView>;
    async fn open_bluetooth_pairing(&self) -> PortResult<()>;
    async fn set_bluetooth_stay_connected(&self, address: &str, stay: bool) -> PortResult<()>;
    async fn wifi(&self) -> PortResult<WifiView>;
    async fn wifi_networks(&self) -> PortResult<Vec<WifiNetworkView>>;
    /// Returns once connected, or with the reason it did not work.
    async fn join_wifi(&self, ssid: &str, password: &str, hidden: bool) -> PortResult<()>;
    async fn forget_wifi(&self, ssid: &str) -> PortResult<()>;
    async fn set_wifi_country(&self, country: &str) -> PortResult<()>;
    async fn request_confirmation(&self, id: &str, name: &str, code: &str) -> PortResult<()>;
    async fn cancel_confirmation(&self, id: &str) -> PortResult<()>;
    /// Answers to confirmations, by id.
    fn confirmations(&self) -> broadcast::Receiver<(String, Outcome)>;
    /// Names of the resources that changed.
    fn changes(&self) -> broadcast::Receiver<&'static str>;
}

/// Batahola.
#[async_trait]
pub trait Player: Send + Sync + 'static {
    async fn playback(&self) -> PortResult<PlaybackView>;
    async fn transport(&self, action: Transport) -> PortResult<()>;
    async fn seek(&self, position_ms: u64) -> PortResult<()>;
    async fn volume(&self) -> PortResult<VolumeView>;
    async fn set_volume(&self, level: Option<u8>, muted: Option<bool>) -> PortResult<()>;
    async fn sound(&self) -> PortResult<SoundView>;
    async fn set_bass(&self, bass: i32) -> PortResult<()>;
    async fn sources(&self) -> PortResult<Vec<SourceView>>;
    async fn activate_source(&self, id: &str) -> PortResult<()>;
    async fn browse(&self, id: &str, path: &str) -> PortResult<Vec<ItemView>>;
    async fn search(&self, id: &str, query: &str, limit: u32) -> PortResult<Vec<ItemView>>;
    async fn play_item(&self, id: &str, item_id: &str) -> PortResult<()>;
    /// Add to the list at `path`; returns the new item's id.
    async fn add_item(&self, id: &str, path: &str, item: &ItemEdit) -> PortResult<String>;
    async fn update_item(
        &self,
        id: &str,
        path: &str,
        item_id: &str,
        changes: &ItemEdit,
    ) -> PortResult<()>;
    async fn remove_item(&self, id: &str, path: &str, item_id: &str) -> PortResult<()>;
    /// Names of the resources that changed.
    fn changes(&self) -> broadcast::Receiver<&'static str>;
}

/// In-memory daemons for tests.
#[cfg(test)]
pub mod fake {
    use std::sync::Mutex;

    use super::*;

    #[derive(Debug)]
    pub struct FakeDevice {
        pub name: Mutex<String>,
        pub mode: Mutex<Mode>,
        pub standby_after: Mutex<u32>,
        pub night: Mutex<NightView>,
        pub presets: Mutex<Vec<PresetView>>,
        pub pairing: Mutex<bool>,
        pub phone_stays: Mutex<bool>,
        pub wifi: Mutex<WifiView>,
        /// Confirmations requested, `(id, name, code)`.
        pub requested: Mutex<Vec<(String, String, String)>>,
        pub cancelled: Mutex<Vec<String>>,
        /// The pending confirmation's id, while one is pending.
        pub pending: Mutex<Option<String>>,
        pub answers: broadcast::Sender<(String, Outcome)>,
        pub changed: broadcast::Sender<&'static str>,
    }

    impl Default for FakeDevice {
        fn default() -> Self {
            Self {
                name: Mutex::new("Kitchen".into()),
                mode: Mutex::new(Mode::Active),
                standby_after: Mutex::new(900),
                night: Mutex::new(NightView {
                    enabled: false,
                    start: "22:00".into(),
                    end: "07:00".into(),
                    fade_min: 5,
                    brightness: 30,
                    volume: 70,
                    time_zone: None,
                }),
                presets: Mutex::new(
                    (1..=6)
                        .map(|slot| PresetView {
                            slot,
                            source_id: None,
                            item_id: None,
                            title: None,
                            subtitle: None,
                            artwork_url: None,
                            availability: Availability::Empty,
                        })
                        .collect(),
                ),
                pairing: Mutex::new(false),
                phone_stays: Mutex::new(false),
                wifi: Mutex::new(WifiView {
                    state: WifiState::Disconnected,
                    ssid: None,
                    address: None,
                    country: None,
                }),
                requested: Mutex::new(Vec::new()),
                cancelled: Mutex::new(Vec::new()),
                pending: Mutex::new(None),
                answers: broadcast::channel(16).0,
                changed: broadcast::channel(64).0,
            }
        }
    }

    impl FakeDevice {
        /// The person at the device answers the pending confirmation.
        pub fn answer(&self, outcome: Outcome) {
            if let Some(id) = self.pending.lock().unwrap().take() {
                let _ = self.answers.send((id, outcome));
            }
        }
    }

    #[async_trait]
    impl Device for FakeDevice {
        async fn device(&self) -> PortResult<DeviceView> {
            Ok(DeviceView {
                name: self.name.lock().unwrap().clone(),
                product: "Soundtouch 20".into(),
                variant: "spotty".into(),
                version: "0.1".into(),
                has_display: true,
                api_version: API_VERSION,
            })
        }
        async fn set_name(&self, name: &str) -> PortResult<()> {
            if name.trim().is_empty() || name.len() > 64 {
                return Err(PortError::Invalid("bad name".into()));
            }
            name.trim().clone_into(&mut self.name.lock().unwrap());
            let _ = self.changed.send("device");
            Ok(())
        }
        async fn power(&self) -> PortResult<PowerView> {
            Ok(PowerView {
                mode: self.mode.lock().unwrap().clone(),
                standby_after_s: *self.standby_after.lock().unwrap(),
            })
        }
        async fn set_power(&self, mode: &Mode) -> PortResult<()> {
            mode.clone_into(&mut self.mode.lock().unwrap());
            let _ = self.changed.send("power");
            Ok(())
        }
        async fn set_standby_after(&self, seconds: u32) -> PortResult<()> {
            if seconds != 0 && seconds < 60 {
                return Err(PortError::Invalid("too short".into()));
            }
            *self.standby_after.lock().unwrap() = seconds;
            let _ = self.changed.send("power");
            Ok(())
        }
        async fn night(&self) -> PortResult<NightView> {
            Ok(self.night.lock().unwrap().clone())
        }
        async fn set_night(&self, night: NightView) -> PortResult<()> {
            if night.volume < 10 {
                return Err(PortError::Invalid("too quiet".into()));
            }
            *self.night.lock().unwrap() = night;
            let _ = self.changed.send("night");
            Ok(())
        }
        async fn presets(&self) -> PortResult<Vec<PresetView>> {
            Ok(self.presets.lock().unwrap().clone())
        }
        async fn assign_preset(
            &self,
            slot: u8,
            source_id: &str,
            item_id: &str,
            title: &str,
            subtitle: &str,
            artwork: &str,
        ) -> PortResult<()> {
            let mut presets = self.presets.lock().unwrap();
            let preset = presets
                .get_mut(usize::from(slot) - 1)
                .ok_or_else(|| PortError::Invalid("slot".into()))?;
            let non_empty = |value: &str| (!value.is_empty()).then(|| value.to_owned());
            *preset = PresetView {
                slot,
                source_id: Some(source_id.into()),
                item_id: Some(item_id.into()),
                title: non_empty(title),
                subtitle: non_empty(subtitle),
                artwork_url: crate::artwork::path(artwork),
                availability: Availability::Available,
            };
            let _ = self.changed.send("presets");
            Ok(())
        }
        async fn clear_preset(&self, slot: u8) -> PortResult<()> {
            let mut presets = self.presets.lock().unwrap();
            let preset = presets
                .get_mut(usize::from(slot) - 1)
                .ok_or_else(|| PortError::Invalid("slot".into()))?;
            *preset = PresetView {
                slot,
                source_id: None,
                item_id: None,
                title: None,
                subtitle: None,
                artwork_url: None,
                availability: Availability::Empty,
            };
            Ok(())
        }
        async fn swap_presets(&self, slot: u8, other: u8) -> PortResult<()> {
            let mut presets = self.presets.lock().unwrap();
            presets.swap(usize::from(slot) - 1, usize::from(other) - 1);
            for (slot, preset) in (1..).zip(presets.iter_mut()) {
                preset.slot = slot;
            }
            Ok(())
        }
        async fn activate_preset(&self, slot: u8) -> PortResult<()> {
            let presets = self.presets.lock().unwrap();
            match presets.get(usize::from(slot) - 1) {
                Some(preset) if preset.availability != Availability::Empty => Ok(()),
                _ => Err(PortError::Invalid("empty".into())),
            }
        }
        async fn bluetooth(&self) -> PortResult<BluetoothView> {
            Ok(BluetoothView {
                pairing: *self.pairing.lock().unwrap(),
                devices: vec![BluetoothDeviceView {
                    address: "AA:BB:CC:DD:EE:FF".into(),
                    name: "Phone".into(),
                    connected: true,
                    stay_connected: *self.phone_stays.lock().unwrap(),
                }],
            })
        }
        async fn wifi(&self) -> PortResult<WifiView> {
            Ok(self.wifi.lock().unwrap().clone())
        }

        async fn wifi_networks(&self) -> PortResult<Vec<WifiNetworkView>> {
            Ok(vec![WifiNetworkView {
                ssid: "Home".into(),
                signal: Some(-40),
                security: "password".into(),
                saved: false,
            }])
        }

        async fn join_wifi(&self, ssid: &str, password: &str, _hidden: bool) -> PortResult<()> {
            if password != "correct horse" {
                return Err(PortError::Invalid("the password is wrong".into()));
            }
            let mut wifi = self.wifi.lock().unwrap();
            wifi.state = WifiState::Connected;
            wifi.ssid = Some(ssid.into());
            let _ = self.changed.send("wifi");
            Ok(())
        }

        async fn forget_wifi(&self, ssid: &str) -> PortResult<()> {
            let mut wifi = self.wifi.lock().unwrap();
            if wifi.ssid.as_deref() != Some(ssid) {
                return Err(PortError::Invalid("this network is not saved".into()));
            }
            wifi.state = WifiState::Disconnected;
            wifi.ssid = None;
            Ok(())
        }

        async fn set_wifi_country(&self, country: &str) -> PortResult<()> {
            self.wifi.lock().unwrap().country = Some(country.into());
            Ok(())
        }

        async fn set_bluetooth_stay_connected(&self, address: &str, stay: bool) -> PortResult<()> {
            if address != "AA:BB:CC:DD:EE:FF" {
                return Err(PortError::Invalid("this device is not paired".into()));
            }
            *self.phone_stays.lock().unwrap() = stay;
            Ok(())
        }

        async fn open_bluetooth_pairing(&self) -> PortResult<()> {
            *self.pairing.lock().unwrap() = true;
            let _ = self.changed.send("bluetooth");
            Ok(())
        }
        async fn request_confirmation(&self, id: &str, name: &str, code: &str) -> PortResult<()> {
            let mut pending = self.pending.lock().unwrap();
            if pending.is_some() {
                return Err(PortError::Busy);
            }
            *pending = Some(id.into());
            self.requested
                .lock()
                .unwrap()
                .push((id.into(), name.into(), code.into()));
            Ok(())
        }
        async fn cancel_confirmation(&self, id: &str) -> PortResult<()> {
            let mut pending = self.pending.lock().unwrap();
            if pending.as_deref() == Some(id) {
                *pending = None;
            }
            self.cancelled.lock().unwrap().push(id.into());
            Ok(())
        }
        fn confirmations(&self) -> broadcast::Receiver<(String, Outcome)> {
            self.answers.subscribe()
        }
        fn changes(&self) -> broadcast::Receiver<&'static str> {
            self.changed.subscribe()
        }
    }

    #[derive(Debug)]
    pub struct FakePlayer {
        pub volume: Mutex<VolumeView>,
        pub bass: Mutex<i32>,
        pub status: Mutex<PlaybackStatus>,
        pub active: Mutex<Option<String>>,
        pub transports: Mutex<Vec<Transport>>,
        pub played: Mutex<Vec<(String, String)>>,
        /// Edits of item lists, as text.
        pub edits: Mutex<Vec<String>>,
        pub changed: broadcast::Sender<&'static str>,
    }

    impl Default for FakePlayer {
        fn default() -> Self {
            Self {
                volume: Mutex::new(VolumeView {
                    level: 30,
                    muted: false,
                }),
                bass: Mutex::new(0),
                status: Mutex::new(PlaybackStatus::Stopped),
                active: Mutex::new(None),
                transports: Mutex::new(Vec::new()),
                played: Mutex::new(Vec::new()),
                edits: Mutex::default(),
                changed: broadcast::channel(64).0,
            }
        }
    }

    #[async_trait]
    impl Player for FakePlayer {
        async fn playback(&self) -> PortResult<PlaybackView> {
            Ok(PlaybackView {
                status: *self.status.lock().unwrap(),
                source: self.active.lock().unwrap().clone(),
                track: TrackView {
                    id: Some("song-1".into()),
                    title: Some("Song".into()),
                    ..TrackView::default()
                },
                position_ms: None,
            })
        }
        async fn transport(&self, action: Transport) -> PortResult<()> {
            self.transports.lock().unwrap().push(action);
            Ok(())
        }
        async fn seek(&self, _position_ms: u64) -> PortResult<()> {
            Ok(())
        }
        async fn volume(&self) -> PortResult<VolumeView> {
            Ok(*self.volume.lock().unwrap())
        }
        async fn set_volume(&self, level: Option<u8>, muted: Option<bool>) -> PortResult<()> {
            let mut volume = self.volume.lock().unwrap();
            if let Some(level) = level {
                volume.level = level;
            }
            if let Some(muted) = muted {
                volume.muted = muted;
            }
            let _ = self.changed.send("volume");
            Ok(())
        }
        async fn sound(&self) -> PortResult<SoundView> {
            Ok(SoundView {
                bass: *self.bass.lock().unwrap(),
            })
        }
        async fn set_bass(&self, bass: i32) -> PortResult<()> {
            *self.bass.lock().unwrap() = bass;
            let _ = self.changed.send("sound");
            Ok(())
        }
        async fn sources(&self) -> PortResult<Vec<SourceView>> {
            let active = self.active.lock().unwrap().clone();
            Ok(["aux", "bluetooth"]
                .iter()
                .map(|id| SourceView {
                    id: (*id).into(),
                    name: id.to_uppercase(),
                    icon: (*id == "bluetooth").then(|| (*id).into()),
                    artwork_url: crate::artwork::logo_path(id),
                    active: active.as_deref() == Some(*id),
                    browsable: false,
                    searchable: false,
                    editable: false,
                    can_next: *id == "bluetooth",
                    can_previous: *id == "bluetooth",
                    can_seek: false,
                    connected: true,
                })
                .collect())
        }
        async fn activate_source(&self, id: &str) -> PortResult<()> {
            if !["aux", "bluetooth"].contains(&id) {
                return Err(PortError::NotFound);
            }
            *self.active.lock().unwrap() = Some(id.into());
            let _ = self.changed.send("sources");
            Ok(())
        }
        async fn browse(&self, id: &str, _path: &str) -> PortResult<Vec<ItemView>> {
            if id == "aux" {
                Ok(Vec::new())
            } else {
                Err(PortError::NotFound)
            }
        }
        async fn search(&self, id: &str, _query: &str, _limit: u32) -> PortResult<Vec<ItemView>> {
            self.browse(id, "").await
        }
        async fn add_item(&self, id: &str, path: &str, item: &ItemEdit) -> PortResult<String> {
            self.edits
                .lock()
                .unwrap()
                .push(format!("add {id} {path} {item:?}"));
            Ok("my:1".into())
        }
        async fn update_item(
            &self,
            id: &str,
            path: &str,
            item_id: &str,
            changes: &ItemEdit,
        ) -> PortResult<()> {
            self.edits
                .lock()
                .unwrap()
                .push(format!("update {id} {path} {item_id} {changes:?}"));
            Ok(())
        }
        async fn remove_item(&self, id: &str, path: &str, item_id: &str) -> PortResult<()> {
            if item_id != "my:1" {
                return Err(PortError::NotFound);
            }
            self.edits
                .lock()
                .unwrap()
                .push(format!("remove {id} {path} {item_id}"));
            Ok(())
        }
        async fn play_item(&self, id: &str, item_id: &str) -> PortResult<()> {
            self.played
                .lock()
                .unwrap()
                .push((id.into(), item_id.into()));
            Ok(())
        }
        fn changes(&self) -> broadcast::Receiver<&'static str> {
            self.changed.subscribe()
        }
    }
}
