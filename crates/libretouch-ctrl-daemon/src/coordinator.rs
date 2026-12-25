use std::collections::VecDeque;
use std::sync::Arc;

use libretouch_ctrl_core::{
    BataholaCommand, Command, CommandOrigin, DeviceState, Effect, Event, Policy, reduce,
};
use thiserror::Error;
use tokio::sync::{mpsc, oneshot, watch};

use crate::ports::EffectDispatcher;

#[derive(Debug)]
struct Envelope {
    event: Option<Event>,
    acknowledgement: Option<oneshot::Sender<u64>>,
}

#[derive(Clone, Debug)]
pub struct CoordinatorHandle {
    sender: mpsc::Sender<Envelope>,
    state: watch::Receiver<DeviceState>,
}

#[derive(Debug, Error)]
pub enum SubmitError {
    #[error("coordinator has stopped")]
    Stopped,
}

impl CoordinatorHandle {
    pub async fn send(&self, event: Event) -> Result<(), SubmitError> {
        self.sender
            .send(Envelope {
                event: Some(event),
                acknowledgement: None,
            })
            .await
            .map_err(|_| SubmitError::Stopped)
    }

    pub async fn send_acknowledged(&self, event: Event) -> Result<u64, SubmitError> {
        let (sender, receiver) = oneshot::channel();
        self.sender
            .send(Envelope {
                event: Some(event),
                acknowledgement: Some(sender),
            })
            .await
            .map_err(|_| SubmitError::Stopped)?;
        receiver.await.map_err(|_| SubmitError::Stopped)
    }

    #[allow(dead_code)] // Stage 2 input and Stage 5 HTTP adapters consume this boundary.
    pub async fn command(
        &self,
        command: Command,
        origin: CommandOrigin,
    ) -> Result<u64, SubmitError> {
        self.send_acknowledged(Event::Command { command, origin })
            .await
    }

    pub fn subscribe(&self) -> watch::Receiver<DeviceState> {
        self.state.clone()
    }

    pub async fn shutdown(self) -> Result<(), SubmitError> {
        self.sender
            .send(Envelope {
                event: None,
                acknowledgement: None,
            })
            .await
            .map_err(|_| SubmitError::Stopped)
    }
}

pub fn spawn(
    queue_capacity: usize,
    policy: Policy,
    dispatcher: Arc<dyn EffectDispatcher>,
) -> (CoordinatorHandle, tokio::task::JoinHandle<()>) {
    assert!(
        queue_capacity > 0,
        "coordinator queue must be bounded and non-empty"
    );
    let (sender, mut receiver) = mpsc::channel::<Envelope>(queue_capacity);
    let (state_sender, state) = watch::channel(DeviceState::default());
    let (effect_sender, effect_receiver) = mpsc::channel::<Effect>(queue_capacity);
    let (shutdown_sender, shutdown_receiver) = watch::channel(false);
    let result_sender = sender.clone();
    let state_receiver = state.clone();
    let effect_task = tokio::spawn(run_effects(
        effect_receiver,
        dispatcher,
        state_receiver,
        result_sender,
        shutdown_receiver.clone(),
    ));

    let coordinator_sender = sender.clone();
    let task = tokio::spawn(async move {
        let mut state = DeviceState::default();
        while let Some(envelope) = receiver.recv().await {
            let Some(event) = envelope.event else {
                let _ = shutdown_sender.send(true);
                break;
            };
            let reduction = reduce(state, event, policy);
            state = reduction.state;
            let _ = state_sender.send_if_modified(|published| {
                if published.revision == state.revision {
                    false
                } else {
                    *published = state.clone();
                    true
                }
            });
            if let Some(acknowledgement) = envelope.acknowledgement {
                let _ = acknowledgement.send(state.revision);
            }
            for effect in reduction.effects {
                match effect {
                    Effect::ArmIdleTimer {
                        generation,
                        deadline,
                    } => {
                        let timer_sender = coordinator_sender.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(deadline).await;
                            let _ = timer_sender
                                .send(Envelope {
                                    event: Some(Event::IdleExpired { generation }),
                                    acknowledgement: None,
                                })
                                .await;
                        });
                    }
                    Effect::CancelIdleTimer { .. } => {}
                    Effect::ArmConfirmationTimer { id, deadline } => {
                        let timer_sender = coordinator_sender.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(deadline).await;
                            let _ = timer_sender
                                .send(Envelope {
                                    event: Some(Event::ConfirmationExpired { id }),
                                    acknowledgement: None,
                                })
                                .await;
                        });
                    }
                    effect => {
                        if effect_sender.send(effect).await.is_err() {
                            return;
                        }
                    }
                }
            }
        }
        drop(effect_sender);
        let _ = effect_task.await;
    });
    (CoordinatorHandle { sender, state }, task)
}

async fn run_effects(
    mut receiver: mpsc::Receiver<Effect>,
    dispatcher: Arc<dyn EffectDispatcher>,
    state: watch::Receiver<DeviceState>,
    result_sender: mpsc::Sender<Envelope>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut pending = VecDeque::new();
    loop {
        let Some(mut effect) = (if let Some(effect) = pending.pop_front() {
            Some(effect)
        } else {
            receiver.recv().await
        }) else {
            break;
        };
        if is_volume_or_render_effect(&effect) && pending.is_empty() {
            let mut latest_volume = is_volume_effect(&effect).then_some(effect.clone());
            let mut render = matches!(effect, Effect::Render);
            while let Ok(next) = receiver.try_recv() {
                if is_volume_effect(&next) {
                    latest_volume = Some(next);
                } else if matches!(next, Effect::Render) {
                    render = true;
                } else {
                    if render {
                        pending.push_back(Effect::Render);
                    }
                    pending.push_back(next);
                    break;
                }
            }
            if let Some(volume) = latest_volume {
                effect = volume;
                if render && !matches!(pending.front(), Some(Effect::Render)) {
                    pending.push_front(Effect::Render);
                }
            } else {
                effect = Effect::Render;
            }
        }
        // The state snapshot is attached by the coordinator, which remains
        // the sole authority for render content.
        let snapshot = state.borrow().clone();
        for event in dispatcher.execute(effect, snapshot).await {
            if *shutdown.borrow() {
                break;
            }
            let envelope = Envelope {
                event: Some(event),
                acknowledgement: None,
            };
            tokio::select! {
                result = result_sender.send(envelope) => {
                    if result.is_err() {
                        return;
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
    }
}

fn is_volume_effect(effect: &Effect) -> bool {
    matches!(effect, Effect::Batahola(BataholaCommand::SetVolume(_)))
}

fn is_volume_or_render_effect(effect: &Effect) -> bool {
    is_volume_effect(effect) || matches!(effect, Effect::Render)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use async_trait::async_trait;
    use libretouch_ctrl_core::{
        BataholaCommand, PlaybackMirror, PlaybackStatus, Preset, PresetSlot,
    };

    use super::*;
    use crate::ports::FakePorts;

    #[tokio::test]
    async fn command_path_publishes_state_and_dispatches_ordered_effects() {
        let ports = Arc::new(FakePorts::default());
        let (handle, task) = spawn(
            8,
            Policy {
                idle_timeout: Duration::from_mins(1),
                volume_step: 0.05,
                bluetooth_pairing_window: Duration::from_mins(1),
                confirmation_window: Duration::from_mins(1),
            },
            ports.clone(),
        );
        let mut states = handle.subscribe();
        handle
            .send(Event::PlaybackObserved(PlaybackMirror {
                connected: true,
                status: PlaybackStatus::Playing,
                ..PlaybackMirror::default()
            }))
            .await
            .unwrap();
        states.changed().await.unwrap();
        assert_eq!(states.borrow().revision, 1);

        let revision = handle
            .command(
                Command::SetActive(false),
                CommandOrigin::Api {
                    client_id: "test".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(revision, 2);
        // The standby reduction emits Suspend and then Render; they must be
        // dispatched in that order even though each effect takes a while.
        let suspend_then_render = |seen: &[Effect]| {
            let suspend = seen.iter().position(|effect| {
                matches!(effect, Effect::Batahola(BataholaCommand::Suspend { .. }))
            })?;
            let render = seen
                .iter()
                .rposition(|effect| matches!(effect, Effect::Render))?;
            Some((suspend, render))
        };
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if let Some((suspend, render)) = suspend_then_render(&ports.seen.lock().unwrap())
                    && render > suspend
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("Suspend, then Render, were not dispatched in order");

        handle.shutdown().await.unwrap();
        task.await.unwrap();
    }

    #[derive(Debug, Default)]
    struct SlowDispatcher {
        completed: AtomicUsize,
    }

    #[async_trait]
    impl EffectDispatcher for SlowDispatcher {
        async fn execute(&self, _effect: Effect, _state: DeviceState) -> Vec<Event> {
            tokio::time::sleep(Duration::from_millis(5)).await;
            self.completed.fetch_add(1, Ordering::SeqCst);
            vec![Event::AdapterStatus {
                subsystem: libretouch_ctrl_core::Subsystem::Persistence,
                status: libretouch_ctrl_core::AdapterStatus::Available,
            }]
        }
    }

    #[tokio::test]
    async fn shutdown_drains_already_queued_effects() {
        let dispatcher = Arc::new(SlowDispatcher::default());
        let (handle, task) = spawn(8, Policy::default(), dispatcher.clone());
        handle
            .command(
                Command::AssignPreset {
                    slot: PresetSlot::new(1).unwrap(),
                    preset: Preset {
                        source_id: "radio".into(),
                        item_id: "station".into(),
                        title: None,
                        subtitle: None,
                        artwork: None,
                    },
                },
                CommandOrigin::Api {
                    client_id: "test".into(),
                },
            )
            .await
            .unwrap();
        handle.shutdown().await.unwrap();
        task.await.unwrap();
        assert_eq!(dispatcher.completed.load(Ordering::SeqCst), 2);
    }

    #[derive(Debug, Default)]
    struct SlowRecordingDispatcher {
        seen: Mutex<Vec<Effect>>,
    }

    #[async_trait]
    impl EffectDispatcher for SlowRecordingDispatcher {
        async fn execute(&self, effect: Effect, _state: DeviceState) -> Vec<Event> {
            self.seen.lock().unwrap().push(effect);
            tokio::time::sleep(Duration::from_millis(20)).await;
            Vec::new()
        }
    }

    #[tokio::test]
    async fn queued_volume_writes_coalesce_to_the_latest_level() {
        let dispatcher = Arc::new(SlowRecordingDispatcher::default());
        let (handle, task) = spawn(16, Policy::default(), dispatcher.clone());

        for step in 1..=9 {
            handle
                .command(
                    Command::SetVolume(f64::from(step) / 10.0),
                    CommandOrigin::Keypad,
                )
                .await
                .unwrap();
        }
        handle.shutdown().await.unwrap();
        task.await.unwrap();

        let seen = dispatcher.seen.lock().unwrap();
        let volumes = seen
            .iter()
            .filter(|effect| is_volume_effect(effect))
            .collect::<Vec<_>>();
        assert!(
            volumes.len() < 9,
            "intermediate queued writes must be dropped"
        );
        assert_eq!(
            volumes.last().copied(),
            Some(&Effect::Batahola(BataholaCommand::SetVolume(0.9)))
        );
    }
}
