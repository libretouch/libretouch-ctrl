use async_trait::async_trait;
use std::sync::Arc;

use libretouch_ctrl_core::{
    BataholaCommand, ConfirmationOutcome, DeviceState, Effect, EffectError, Event, Subsystem,
};

use crate::amplifier::{AmplifierPort, effect_error as amplifier_effect_error};
use crate::api::PairingManager;
use crate::batahola::{BataholaPort, PortError};
use crate::bluetooth::BluetoothManager;
use crate::display::DisplayQueue;
use crate::persistence::PersistenceHandle;

#[async_trait]
pub trait EffectDispatcher: Send + Sync + 'static {
    async fn execute(&self, effect: Effect, state: DeviceState) -> Vec<Event>;
}

#[derive(Debug, Default)]
#[allow(dead_code)] // Retained as the no-I/O adapter for tests and disabled builds.
pub struct NoopPorts;

#[async_trait]
impl EffectDispatcher for NoopPorts {
    async fn execute(&self, effect: Effect, _state: DeviceState) -> Vec<Event> {
        let unavailable = |subsystem: Subsystem| {
            EffectError::unavailable(format!("{subsystem:?} adapter is not implemented"))
        };
        match effect {
            Effect::Batahola(BataholaCommand::Suspend { operation }) => {
                vec![Event::BataholaSuspended {
                    operation,
                    result: Err(unavailable(Subsystem::Batahola)),
                }]
            }
            Effect::Batahola(BataholaCommand::Resume { operation }) => {
                vec![Event::BataholaResumed {
                    operation,
                    result: Err(unavailable(Subsystem::Batahola)),
                }]
            }
            Effect::SetAmplifierStandby { operation, standby } => vec![Event::AmplifierSet {
                operation,
                standby,
                result: Err(unavailable(Subsystem::Amplifier)),
            }],
            Effect::Batahola(command) => {
                tracing::debug!(?command, "ignored command for disabled Batahola adapter");
                Vec::new()
            }
            Effect::Render
            | Effect::Persist(_)
            | Effect::OpenApiPairing { .. }
            | Effect::CloseApiPairing { .. }
            | Effect::OpenBluetoothPairing { .. }
            | Effect::CloseBluetoothPairing { .. }
            | Effect::ConfirmationResolved { .. }
            | Effect::ApplyDeviceName(_) => Vec::new(),
            Effect::ArmIdleTimer { .. }
            | Effect::CancelIdleTimer { .. }
            | Effect::ArmConfirmationTimer { .. } => {
                unreachable!("timer effects are owned by the coordinator")
            }
        }
    }
}

#[derive(Debug)]
pub struct Ports {
    pub batahola: Arc<dyn BataholaPort>,
    pub amplifier: Option<Arc<dyn AmplifierPort>>,
    pub display: Option<DisplayQueue>,
    pub persistence: PersistenceHandle,
    pub pairing: Option<PairingManager>,
    pub bluetooth: Option<BluetoothManager>,
    /// Where confirmation outcomes go: the D-Bus interface's signal.
    pub confirmations: tokio::sync::broadcast::Sender<(String, ConfirmationOutcome)>,
}

#[async_trait]
#[allow(clippy::too_many_lines)] // One arm per effect keeps the dispatch table in one place.
impl EffectDispatcher for Ports {
    async fn execute(&self, effect: Effect, state: DeviceState) -> Vec<Event> {
        match effect {
            Effect::Batahola(command) => {
                let suspend = match command {
                    BataholaCommand::Suspend { operation } => Some((operation, true)),
                    BataholaCommand::Resume { operation } => Some((operation, false)),
                    _ => None,
                };
                let result = self.batahola.command(command).await.map_err(effect_error);
                match suspend {
                    Some((operation, true)) => vec![Event::BataholaSuspended { operation, result }],
                    Some((operation, false)) => vec![Event::BataholaResumed { operation, result }],
                    None => {
                        if let Err(error) = result {
                            tracing::warn!(code = %error.code, "Batahola command failed");
                        }
                        Vec::new()
                    }
                }
            }
            Effect::SetAmplifierStandby { operation, standby } => {
                let result = if let Some(amplifier) = &self.amplifier {
                    amplifier
                        .set_standby(standby)
                        .await
                        .map_err(amplifier_effect_error)
                } else {
                    Err(EffectError::unavailable("amplifier adapter is disabled"))
                };
                vec![Event::AmplifierSet {
                    operation,
                    standby,
                    result,
                }]
            }
            Effect::Render => {
                if let Some(bluetooth) = &self.bluetooth {
                    bluetooth.set_confirming(state.confirmation.is_some());
                }
                if let Some(display) = &self.display {
                    display.enqueue(state);
                }
                Vec::new()
            }
            Effect::ConfirmationResolved { id, outcome } => {
                tracing::info!(outcome = outcome.as_str(), "confirmation resolved");
                let _ = self.confirmations.send((id, outcome));
                Vec::new()
            }
            Effect::ApplyDeviceName(name) => {
                if let Some(bluetooth) = &self.bluetooth {
                    bluetooth.set_alias(name);
                }
                Vec::new()
            }
            Effect::Persist(state) => {
                if let Err(error) = self.persistence.replace_presets(state).await {
                    return vec![Event::AdapterStatus {
                        subsystem: Subsystem::Persistence,
                        status: libretouch_ctrl_core::AdapterStatus::Unavailable(EffectError {
                            code: "write_queue_failed".into(),
                            detail: error.to_string(),
                        }),
                    }];
                }
                Vec::new()
            }
            Effect::OpenApiPairing { operation } => {
                if !matches!(
                    state.display,
                    libretouch_ctrl_core::DisplayState::Visible
                        | libretouch_ctrl_core::DisplayState::Blank
                ) {
                    return vec![Event::ApiPairingClosed { operation }];
                }
                self.pairing.as_ref().map_or_else(
                    || vec![Event::ApiPairingClosed { operation }],
                    |pairing| pairing.open(operation),
                )
            }
            Effect::CloseApiPairing { operation } => {
                if let Some(pairing) = &self.pairing {
                    pairing.close(operation);
                }
                Vec::new()
            }
            Effect::OpenBluetoothPairing {
                operation,
                duration,
            } => {
                if let Some(bluetooth) = &self.bluetooth {
                    bluetooth.open_pairing(operation, duration);
                    Vec::new()
                } else {
                    vec![Event::BluetoothPairingWindowClosed { operation }]
                }
            }
            Effect::CloseBluetoothPairing { operation } => {
                if let Some(bluetooth) = &self.bluetooth {
                    bluetooth.close_pairing(operation).await;
                }
                Vec::new()
            }
            Effect::ArmIdleTimer { .. }
            | Effect::CancelIdleTimer { .. }
            | Effect::ArmConfirmationTimer { .. } => {
                unreachable!("timer effects are owned by the coordinator")
            }
        }
    }
}

fn effect_error(error: PortError) -> EffectError {
    let code = match error {
        PortError::Unavailable => "unavailable",
        PortError::Timeout => "timeout",
        PortError::Rejected => "rejected",
        PortError::Protocol => "protocol",
    };
    EffectError {
        code: code.into(),
        detail: error.to_string(),
    }
}

#[cfg(test)]
#[derive(Debug, Default)]
pub struct FakePorts {
    pub seen: std::sync::Mutex<Vec<Effect>>,
    pub responses: std::sync::Mutex<std::collections::VecDeque<Vec<Event>>>,
}

#[cfg(test)]
#[async_trait]
impl EffectDispatcher for FakePorts {
    async fn execute(&self, effect: Effect, _state: DeviceState) -> Vec<Event> {
        self.seen.lock().unwrap().push(effect);
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_default()
    }
}
