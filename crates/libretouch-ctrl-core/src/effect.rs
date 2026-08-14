use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{OperationId, Preset};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum BataholaCommand {
    Play,
    Pause,
    Next,
    Previous,
    SetVolume(f64),
    SetMuted(bool),
    SelectSource(String),
    ActivateSourceItem { source_id: String, item_id: String },
    Suspend { operation: OperationId },
    Resume { operation: OperationId },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistentState {
    pub presets: [Option<Preset>; 6],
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
    OpenApiPairing {
        operation: OperationId,
    },
    CloseApiPairing {
        operation: OperationId,
    },
    OpenBluetoothPairing {
        operation: OperationId,
        duration: Duration,
    },
    CloseBluetoothPairing {
        operation: OperationId,
    },
}
