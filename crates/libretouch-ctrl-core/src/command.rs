use serde::{Deserialize, Serialize};

use crate::Preset;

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
    AssignPreset { slot: PresetSlot, preset: Preset },
    ClearPreset(PresetSlot),
    BeginApiPairing,
    BeginBluetoothPairing,
    CancelForeground,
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
    Api { client_id: String },
}
