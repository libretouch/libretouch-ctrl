//! Pure policy model for libretouch-ctrl.

#![deny(unsafe_code)]

pub mod command;
pub mod effect;
pub mod event;
pub mod night;
pub mod reducer;
pub mod state;

pub use command::{Command, CommandOrigin, PresetSlot, VolumeDirection};
pub use effect::{BataholaCommand, Effect, PersistentState};
pub use event::{AdapterStatus, EffectError, Event};
pub use night::NightMode;
pub use reducer::{Policy, Reduction, reduce};
pub use state::{
    AmplifierState, BluetoothDevice, BluetoothPairingSession, ConfirmationOutcome,
    ConfirmationSession, DegradedReason, DeviceState, DisplayState, MAX_DEVICE_NAME_BYTES,
    MAX_IDENTIFIER_BYTES, MAX_LABEL_BYTES, OperatingMode, OperationId, PairingCode, PlaybackMirror,
    PlaybackStatus, PositionAnchor, Preset, STANDBY_AFTER_SECONDS, Subsystem, TrackMetadata,
    WakeCause, WifiSetupMethod, WifiSetupSession, WifiSetupView, is_valid_standby_after,
};
