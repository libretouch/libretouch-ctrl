//! The `org.libretouch.Control1` D-Bus interface of libretouch-ctrl.
//!
//! libretouch-ctrl serves it; network adapters such as libretouch-http use
//! [`ControlProxy`] to reach the device functions that belong to it: the
//! operating mode, the device name, presets, the Bluetooth pairing window,
//! and confirmations by the person at the device. See `docs/http-api.md`.

use serde::{Deserialize, Serialize};
use zbus::zvariant::Type;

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
    ) -> zbus::Result<()>;
    fn clear_preset(&self, slot: u8) -> zbus::Result<()>;
    fn activate_preset(&self, slot: u8) -> zbus::Result<()>;

    /// Whether the Bluetooth pairing window is open.
    #[zbus(property)]
    fn bluetooth_pairing(&self) -> zbus::Result<bool>;
    /// Open the 60-second Bluetooth pairing window.
    fn open_bluetooth_pairing(&self) -> zbus::Result<()>;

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
