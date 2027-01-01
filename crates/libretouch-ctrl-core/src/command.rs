use serde::{Deserialize, Serialize};

use crate::{PairingCode, Preset};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Command {
    SetActive(bool),
    TogglePower,
    PlayPause,
    Play,
    Pause,
    Next,
    Previous,
    SetVolume(f64),
    AdjustVolume(VolumeDirection),
    SetMuted(bool),
    SelectSource(String),
    SelectPreset(PresetSlot),
    AssignPreset {
        slot: PresetSlot,
        preset: Preset,
    },
    ClearPreset(PresetSlot),
    /// Exchange what two slots have; either may be empty.
    SwapPresets(PresetSlot, PresetSlot),
    BeginBluetoothPairing,
    /// Show the menu with the ways to set up the Wi-Fi connection.
    BeginWifiSetup,
    CancelForeground,
    /// Ask the person at the device to confirm a request, such as a client
    /// enrolling over the network: the display shows `name` and `code`, the
    /// Aux key confirms and the power key rejects. Only one at a time.
    RequestConfirmation {
        id: String,
        name: String,
        code: PairingCode,
    },
    CancelConfirmation {
        id: String,
    },
    /// The user-visible device name, 1 to 64 bytes.
    SetDeviceName(String),
    /// Seconds without playback before standby; zero for never.
    SetStandbyAfter(u32),
    SetNightMode(crate::NightMode),
    /// Whether the paired device at `address` stays connected in standby.
    SetBluetoothStays {
        address: String,
        stays: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum VolumeDirection {
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct PresetSlot(u8);

impl PresetSlot {
    #[must_use]
    pub const fn new(value: u8) -> Option<Self> {
        if value >= 1 && value <= 6 {
            Some(Self(value))
        } else {
            None
        }
    }

    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum CommandOrigin {
    Keypad,
    Ir,
    Api {
        client_id: String,
    },
    /// A local D-Bus client, such as a network adapter process.
    Bus,
}
