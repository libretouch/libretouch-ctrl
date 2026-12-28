//! The `org.libretouch.Control1` D-Bus interface of libretouch-ctrl.
//!
//! libretouch-ctrl serves it; network adapters such as libretouch-http use
//! [`ControlProxy`] to reach the device functions that belong to it: the
//! operating mode, the device name, presets, the Bluetooth pairing window,
//! and confirmations by the person at the device. See `docs/http-api.md`.

use serde::{Deserialize, Serialize};
use zbus::{OwnedVariant, Variant, zvariant::Type};

/// Well-known bus name, on the system bus.
pub const BUS_NAME: &str = "org.libretouch.Control";
/// Object path of the interface.
pub const OBJECT_PATH: &str = "/org/libretouch/Control";
/// Interface name.
pub const INTERFACE: &str = "org.libretouch.Control1";

/// Error names the interface returns besides the `org.freedesktop.DBus`
/// standard ones.
pub mod errors {
    /// A confirmation is already pending.
    pub const BUSY: &str = "org.libretouch.Error.Busy";
}

/// `Mode` values.
pub mod mode {
    pub const STARTING: &str = "starting";
    pub const ACTIVE: &str = "active";
    pub const STANDBY: &str = "standby";
}

/// `ConfirmationResult` outcomes.
pub mod outcome {
    pub const CONFIRMED: &str = "confirmed";
    pub const REJECTED: &str = "rejected";
    pub const EXPIRED: &str = "expired";
}

/// `Wifi` and `ScanWifi` values.
pub mod wifi {
    /// `WifiStatus::state`; empty without working Wi-Fi.
    pub const DISCONNECTED: &str = "disconnected";
    pub const CONNECTING: &str = "connecting";
    pub const CONNECTED: &str = "connected";
    /// `WifiNetwork::security`.
    pub const OPEN: &str = "open";
    pub const PASSWORD: &str = "password";
    /// Such as company logins.
    pub const UNSUPPORTED: &str = "unsupported";
}

/// The Wi-Fi connection, as the `Wifi` property carries it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct WifiStatus {
    /// One of [`wifi`]'s states; empty when there is no working Wi-Fi.
    pub state: String,
    /// The network connected or connecting to, else empty.
    pub ssid: String,
    /// The IPv4 address, once there is one.
    pub address: String,
    /// Two letters; empty until set. Decides which channels may be used.
    pub country: String,
}

/// A network in range, or a saved one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct WifiNetwork {
    pub ssid: String,
    /// In dBm, so negative; 0 when out of range.
    pub signal: i32,
    /// One of [`wifi`]'s security values.
    pub security: String,
    pub saved: bool,
}

/// When the display is darker and the speaker quieter, and by how much.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type, Variant, OwnedVariant)]
pub struct NightMode {
    pub enabled: bool,
    /// When it begins and ends, in minutes after midnight.
    pub start: u16,
    pub end: u16,
    /// How many minutes it takes to fade in and out, 1 to 60.
    pub fade: u16,
    /// The display's brightness at night, 1 to 100 percent of the usual one.
    pub brightness: u8,
    /// What full volume stands for at night, 10 to 100 percent.
    pub volume: u8,
    /// The IANA name, such as `Europe/Berlin`; UTC while empty.
    pub time_zone: String,
}

/// A paired Bluetooth device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type, Variant, OwnedVariant)]
pub struct BluetoothDevice {
    /// Such as `AA:BB:CC:DD:EE:FF`.
    pub address: String,
    pub name: String,
    pub connected: bool,
    /// Whether it stays connected when the speaker goes to standby.
    pub stays_connected: bool,
}

/// One preset slot as the `Presets` property carries it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct PresetEntry {
    /// 1 to 6.
    pub slot: u8,
    /// Empty for an empty slot.
    pub source_id: String,
    pub item_id: String,
    pub title: String,
    pub subtitle: String,
    /// The address of a cover or logo, or empty.
    pub artwork: String,
    /// `"available"`, `"unavailable"` (its source is not registered) or
    /// `"empty"`.
    pub availability: String,
}

#[zbus::proxy(
    interface = "org.libretouch.Control1",
    default_service = "org.libretouch.Control",
    default_path = "/org/libretouch/Control"
)]
pub trait Control {
    /// `"starting"`, `"active"` or `"standby"`. A transition reports its
    /// target.
    #[zbus(property)]
    fn mode(&self) -> zbus::Result<String>;
    /// Request `"active"` or `"standby"`, with the same policy as the
    /// power key.
    fn set_mode(&self, mode: &str) -> zbus::Result<()>;

    /// User-visible name, 1 to 64 bytes; also the Bluetooth alias. Empty
    /// until set.
    #[zbus(property)]
    fn device_name(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn set_device_name(&self, name: &str) -> zbus::Result<()>;

    /// Seconds without playback before standby, 60 to 86400, or 0 for never.
    #[zbus(property)]
    fn standby_after(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn set_standby_after(&self, seconds: u32) -> zbus::Result<()>;

    #[zbus(property)]
    fn night_mode(&self) -> zbus::Result<NightMode>;
    #[zbus(property)]
    fn set_night_mode(&self, night: NightMode) -> zbus::Result<()>;

    /// For example `"SoundTouch 20 Series III"`.
    #[zbus(property)]
    fn product(&self) -> zbus::Result<String>;
    /// Board variant, for example `"spotty"`.
    #[zbus(property)]
    fn variant(&self) -> zbus::Result<String>;
    /// Firmware version.
    #[zbus(property)]
    fn version(&self) -> zbus::Result<String>;
    /// Whether the device can show codes.
    #[zbus(property)]
    fn has_display(&self) -> zbus::Result<bool>;

    #[zbus(property)]
    fn presets(&self) -> zbus::Result<Vec<PresetEntry>>;
    fn assign_preset(
        &self,
        slot: u8,
        source_id: &str,
        item_id: &str,
        title: &str,
        subtitle: &str,
        artwork: &str,
    ) -> zbus::Result<()>;
    fn clear_preset(&self, slot: u8) -> zbus::Result<()>;
    /// Exchange what two slots have; either may be empty.
    fn swap_presets(&self, slot: u8, other: u8) -> zbus::Result<()>;
    fn activate_preset(&self, slot: u8) -> zbus::Result<()>;

    /// Whether the Bluetooth pairing window is open.
    #[zbus(property)]
    fn bluetooth_pairing(&self) -> zbus::Result<bool>;
    /// Open the 60-second Bluetooth pairing window.
    fn open_bluetooth_pairing(&self) -> zbus::Result<()>;
    /// The paired devices.
    #[zbus(property)]
    fn bluetooth_devices(&self) -> zbus::Result<Vec<BluetoothDevice>>;
    /// Let a paired device stay connected in standby, so that it can wake the
    /// speaker, or not.
    fn set_bluetooth_stays_connected(&self, address: &str, stays: bool) -> zbus::Result<()>;

    #[zbus(property)]
    fn wifi(&self) -> zbus::Result<WifiStatus>;
    /// Look for networks; takes a few seconds. Strongest first, then saved
    /// ones out of range.
    fn scan_wifi(&self) -> zbus::Result<Vec<WifiNetwork>>;
    /// Join a network and remember it; an empty password means an open one.
    /// Returns once connected, within about 30 seconds. A network that
    /// cannot be joined is not kept, and the previous one is taken up again.
    fn join_wifi(&self, ssid: &str, password: &str, hidden: bool) -> zbus::Result<()>;
    fn forget_wifi(&self, ssid: &str) -> zbus::Result<()>;
    /// Two capital letters.
    fn set_wifi_country(&self, country: &str) -> zbus::Result<()>;

    /// Ask the person at the device to confirm: the display shows `name`
    /// and the six-digit `code`, the Aux key confirms, the power key
    /// rejects. The answer arrives as [`ConfirmationResult`] with the same
    /// `id`. Fails with [`errors::BUSY`] while another is pending.
    fn request_confirmation(&self, id: &str, name: &str, code: &str) -> zbus::Result<()>;
    fn cancel_confirmation(&self, id: &str) -> zbus::Result<()>;
    /// `result` is one of [`outcome`].
    #[zbus(signal)]
    fn confirmation_result(&self, id: &str, result: &str) -> zbus::Result<()>;
}
