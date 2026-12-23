use crate::{
    Command, CommandOrigin, OperationId, PairingCode, PersistentState, PlaybackMirror, Subsystem,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EffectError {
    pub code: String,
    pub detail: String,
}

impl EffectError {
    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self {
            code: "unavailable".into(),
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AdapterStatus {
    Available,
    Unavailable(EffectError),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Command {
        command: Command,
        origin: CommandOrigin,
    },
    PersistentLoaded(Box<PersistentState>),
    ApiPairingOpened {
        operation: OperationId,
        code: PairingCode,
        certificate_fingerprint: String,
    },
    ApiPairingClosed {
        operation: OperationId,
    },
    BluetoothPairingOpened {
        operation: OperationId,
        passkey: PairingCode,
    },
    BluetoothPairingClosed {
        operation: OperationId,
    },
    BluetoothPairingWindowClosed {
        operation: OperationId,
    },
    PlaybackObserved(PlaybackMirror),
    SourcePluginActivated,
    Activity,
    IdleExpired {
        generation: u64,
    },
    AdapterStatus {
        subsystem: Subsystem,
        status: AdapterStatus,
    },
    AmplifierSet {
        operation: OperationId,
        standby: bool,
        result: Result<(), EffectError>,
    },
    AmplifierFaultObserved(bool),
    DisplayPresented {
        revision: u64,
        blank: bool,
        result: Result<(), EffectError>,
    },
    BataholaSuspended {
        operation: OperationId,
        result: Result<(), EffectError>,
    },
    BataholaResumed {
        operation: OperationId,
        result: Result<(), EffectError>,
    },
    ConfirmationExpired {
        id: String,
    },
    /// The daemon is stopping. Enter standby the quiet way — Batahola fades
    /// the source into pause, then the amplifier goes to standby — and stay
    /// there: nothing may wake the device again.
    ShutdownRequested,
}
