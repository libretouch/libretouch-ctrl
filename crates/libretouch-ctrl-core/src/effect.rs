use std::collections::BTreeSet;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{ConfirmationOutcome, OperationId, Preset, WifiSetupMethod};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum BataholaCommand {
    Play,
    Pause,
    Next,
    Previous,
    SetVolume(f64),
    SetMuted(bool),
    /// What full volume stands for, 0 to 1.
    SetMaxVolume(f64),
    SelectSource(String),
    ActivateSourceItem {
        source_id: String,
        item_id: String,
    },
    Suspend {
        operation: OperationId,
    },
    Resume {
        operation: OperationId,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistentState {
    pub presets: [Option<Preset>; 6],
    #[serde(default)]
    pub device_name: Option<String>,
    #[serde(default)]
    pub standby_after: Option<u32>,
    #[serde(default)]
    pub night: crate::NightMode,
    /// Addresses of the Bluetooth devices that stay connected in standby.
    #[serde(default)]
    pub bluetooth_stays: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)] // Keeps the documented effect contract direct and serializable.
pub enum Effect {
    Batahola(BataholaCommand),
    SetAmplifierStandby {
        operation: OperationId,
        standby: bool,
    },
    ArmIdleTimer {
        generation: u64,
        deadline: Duration,
    },
    CancelIdleTimer {
        generation: u64,
    },
    Render,
    Persist(PersistentState),
    OpenBluetoothPairing {
        operation: OperationId,
        duration: Duration,
    },
    CloseBluetoothPairing {
        operation: OperationId,
    },
    /// Disconnect the devices at these addresses; they stay paired.
    DisconnectBluetooth(Vec<String>),
    /// Start setting up Wi-Fi by `method`, ending any other setup.
    StartWifiSetup {
        operation: OperationId,
        /// `None` for the menu, which only has to end after a while.
        method: Option<WifiSetupMethod>,
    },
    StopWifiSetup {
        operation: OperationId,
    },
    /// Report a confirmation's outcome after `deadline` unless it resolved
    /// before; owned by the coordinator, like the idle timer.
    ArmConfirmationTimer {
        id: String,
        deadline: Duration,
    },
    ConfirmationResolved {
        id: String,
        outcome: ConfirmationOutcome,
    },
    /// The device name changed: the Bluetooth alias follows it.
    ApplyDeviceName(String),
}
