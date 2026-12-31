//! What the display shows: the views, and the worker that keeps the panel up
//! to date. [`scene`] draws the views.

mod scene;

use std::time::{Duration, Instant};

use async_trait::async_trait;
use libretouch_ctrl_core::{
    DeviceState, EffectError, Event, OperatingMode, PlaybackMirror, PlaybackStatus, Subsystem,
    WifiSetupView,
};
use thiserror::Error;
use tokio::sync::watch;

use crate::config::DisplayConfig;
use crate::coordinator::CoordinatorHandle;
pub use libretouch_panel::Frame;
use scene::Player;

/// Where playback is in something with a length.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Progress {
    /// Where it was at `since`.
    position: Duration,
    since: Instant,
    /// Whether it goes on from there.
    moving: bool,
    length: Duration,
}

impl Progress {
    fn from_playback(playback: &PlaybackMirror) -> Option<Self> {
        let length = playback
            .metadata
            .duration
            .filter(|length| !length.is_zero())?;
        let anchor = playback.position?;
        Some(Self {
            position: anchor.position,
            since: crate::batahola::epoch() + anchor.observed_at,
            moving: playback.status == PlaybackStatus::Playing,
            length,
        })
    }

    /// How many of `steps` equal parts are over.
    fn step(&self, steps: u32, now: Instant) -> u32 {
        let mut position = self.position;
        if self.moving {
            position += now.saturating_duration_since(self.since);
        }
        let step = position.as_nanos() * u128::from(steps) / self.length.as_nanos();
        u32::try_from(step).unwrap_or(steps).min(steps)
    }

    /// When the next part is over.
    fn next_step(&self, steps: u32, now: Instant) -> Option<Instant> {
        let next = self.step(steps, now) + 1;
        if !self.moving || next > steps {
            return None;
        }
        // Rounded up, to be past the edge.
        let at = self.length * next / steps + Duration::from_micros(1);
        self.since.checked_add(at.checked_sub(self.position)?)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DisplayView {
    /// Shown once at startup, for `display.splash_seconds`, before any state
    /// is rendered.  Not reachable from `DeviceState` -- it is deliberately
    /// outside the state machine so it appears even when the device boots
    /// straight into standby and every state-driven view would be blank.
    Splash,
    Starting,
    /// Texts are empty if there are none.
    Active {
        source: String,
        title: String,
        artist: String,
        volume_percent: u8,
        muted: bool,
        status: PlaybackStatus,
        progress: Option<Progress>,
    },
    Standby,
    BluetoothPairing {
        passkey: String,
    },
    BluetoothPairingReady,
    WifiSetup(WifiSetupView),
    Confirm {
        name: String,
        code: String,
    },
    Degraded {
        subsystem: String,
        detail: String,
    },
}

impl DisplayView {
    #[must_use]
    pub fn from_state(state: &DeviceState) -> Self {
        if let Some(confirmation) = &state.confirmation {
            return Self::Confirm {
                name: confirmation.name.clone(),
                code: confirmation.code.expose().into(),
            };
        }
        if let Some(setup) = &state.wifi_setup {
            return Self::WifiSetup(setup.view.clone());
        }
        if let Some(pairing) = &state.bluetooth_pairing {
            return Self::BluetoothPairing {
                passkey: pairing.passkey.expose().into(),
            };
        }
        if state.bluetooth_pairing_window.is_some() {
            return Self::BluetoothPairingReady;
        }
        match state.operating_mode {
            OperatingMode::Starting => return Self::Starting,
            OperatingMode::Standby => return Self::Standby,
            _ => {}
        }
        // Everything else plays without Bluetooth, which also takes longer to
        // start than the rest.
        let mut problems = state
            .degraded
            .iter()
            .filter(|(subsystem, _)| **subsystem != Subsystem::Bluetooth);
        if let Some((subsystem, reason)) = problems.next() {
            return Self::Degraded {
                subsystem: format!("{subsystem:?}"),
                detail: reason.detail.clone(),
            };
        }
        let playback = &state.playback;
        let source = playback.active_source.as_deref().unwrap_or_default();
        let text = |text: &Option<String>| text.as_deref().unwrap_or_default().trim().to_owned();
        let name = playback
            .metadata
            .station
            .as_ref()
            .or_else(|| playback.available_sources.get(source))
            .map(|name| name.trim())
            .filter(|name| !name.is_empty());
        Self::Active {
            source: name.unwrap_or(source).to_owned(),
            title: text(&playback.metadata.title),
            artist: text(&playback.metadata.artist),
            volume_percent: volume_percent(playback.volume),
            muted: playback.muted,
            status: playback.status,
            progress: Progress::from_playback(playback),
        }
    }
}

/// How bright a view is. At night too, a phone has to be able to read a code.
fn brightness(state: &DeviceState, view: &DisplayView) -> u8 {
    match view {
        DisplayView::WifiSetup(_) => 100,
        _ => state.night.brightness_at(state.night_level.unwrap_or(0)),
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn volume_percent(volume: f64) -> u8 {
    // The core normalizes volume, and this clamp proves the rounded value is 0..=100.
    (volume.clamp(0.0, 1.0) * 100.0).round() as u8
}

#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum DisplayError {
    #[error("display unavailable: {0}")]
    Unavailable(String),
}

fn effect_error(error: &DisplayError) -> EffectError {
    let DisplayError::Unavailable(_) = error;
    EffectError {
        code: "unavailable".into(),
        detail: error.to_string(),
    }
}

#[async_trait]
pub trait DisplayPort: Send + 'static {
    /// Show a frame at the given time, or now. One for now replaces those
    /// that are still waiting for their time.
    async fn show(&mut self, frame: Frame, at: Option<Instant>) -> Result<(), DisplayError>;
    async fn blank(&mut self) -> Result<(), DisplayError>;
    /// Set the brightness in percent of the usual one. It stays until it is
    /// set again, and has no effect on the frames themselves.
    async fn set_brightness(&mut self, percent: u8);
}

#[derive(Clone, Debug)]
pub struct DisplayQueue {
    sender: watch::Sender<Option<DeviceState>>,
}

impl DisplayQueue {
    #[must_use]
    pub fn new() -> (Self, watch::Receiver<Option<DeviceState>>) {
        let (sender, receiver) = watch::channel(None);
        (Self { sender }, receiver)
    }

    pub fn enqueue(&self, state: DeviceState) {
        self.sender.send_replace(Some(state));
    }
}

pub fn spawn(
    config: &DisplayConfig,
    receiver: watch::Receiver<Option<DeviceState>>,
    coordinator: CoordinatorHandle,
    started: impl Future<Output = ()> + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    tracing::info!(
        splash_seconds = config.splash_seconds,
        reconnect_max_seconds = config.reconnect_max_seconds,
        "display worker starting"
    );
    // The panel belongs to libretouch-displayd; see displayd.rs on why this
    // daemon no longer opens the DRM card itself.
    let port: Box<dyn DisplayPort> = Box::new(crate::displayd::DisplaydPort::new());
    tokio::spawn(run_worker(
        port,
        receiver,
        coordinator,
        Duration::from_millis(config.reconnect_initial_milliseconds),
        Duration::from_secs(config.reconnect_max_seconds),
        Duration::from_secs(config.splash_seconds),
        async {
            let _ = tokio::time::timeout(START_LIMIT, started).await;
        },
    ))
}

/// How long the progress bar may stay when something does not start.
const START_LIMIT: Duration = Duration::from_secs(30);

/// How long before its time a frame is sent. It covers the moments in which
/// this program or the connection is slow.
const AHEAD: Duration = Duration::from_millis(175);

/// Send the picture's own changes ahead of time, from the one shown at `shown`
/// on, until one cannot be sent. Never returns while nothing is on the panel.
///
/// It can be dropped at any point: a frame depends only on the view and the
/// time, and the next frame for now replaces what was sent ahead.
async fn animate(
    port: &mut dyn DisplayPort,
    player: &Player,
    shown: Option<Instant>,
) -> Option<()> {
    let mut last = shown;
    while let Some(change) = last.and_then(|last| player.next_change(last)) {
        if let Some(send) = change.checked_sub(AHEAD) {
            tokio::time::sleep_until(send.into()).await;
        }
        if port.show(player.frame(change), Some(change)).await.is_err() {
            return Some(());
        }
        last = Some(change);
    }
    std::future::pending().await
}

/// Show a page with the version for a while.
///
/// Drawn before the state loop is entered, so it does not compete with a
/// state frame and cannot be pre-empted by one arriving early.  Failure is
/// logged and otherwise ignored: a broken splash must not stop the device
/// from working.
async fn show_splash(port: &mut dyn DisplayPort, player: &Player, splash: Duration) {
    if splash.is_zero() {
        return;
    }
    match port.show(player.frame(Instant::now()), None).await {
        Ok(()) => tracing::info!(seconds = splash.as_secs(), "splash shown"),
        // Warn, not error: on a device built without an OLED the display
        // server exits at boot and every present fails for the life of the
        // system.  That is a supported configuration -- one image serves
        // display and display-less devices alike -- so it must not look
        // like a fault in the journal.
        Err(error) => tracing::warn!(
            %error,
            "splash could not be shown; either the display server is still \
             starting or this device has no display"
        ),
    }
    tokio::time::sleep(splash).await;
    tracing::debug!("splash finished, following device state");
}

/// Whether nobody has asked for `view`, so that the progress bar may stay. A
/// start passes through these modes on its way to standby.
fn waits_for_start(state: &DeviceState, view: &DisplayView) -> bool {
    match view {
        DisplayView::Starting | DisplayView::Standby => true,
        DisplayView::Active { .. } | DisplayView::Degraded { .. } => {
            matches!(state.operating_mode, OperatingMode::EnteringStandby { .. })
        }
        _ => false,
    }
}

/// Put the state on the panel.
///
/// Until `started`, the display server shows a progress bar. Standby would
/// take it away, so it waits until then, but not what someone wants to see who
/// presses a button.
async fn run_worker(
    mut port: Box<dyn DisplayPort>,
    mut receiver: watch::Receiver<Option<DeviceState>>,
    coordinator: CoordinatorHandle,
    initial_backoff: Duration,
    max_backoff: Duration,
    splash: Duration,
    started: impl Future<Output = ()>,
) {
    let mut player = Player::new(DisplayView::Splash, Instant::now());
    show_splash(port.as_mut(), &player, splash).await;

    let mut backoff = initial_backoff;
    // Only the first failure of a run is worth a warning.  Without this a
    // display-less device logs one every `max_backoff` for as long as it is
    // powered on, which buries everything else in the journal.
    let mut failing = false;
    // The state on the panel and since when, once there is one: only then does
    // it move.
    let mut shown: Option<(DeviceState, Instant)> = None;
    tokio::pin!(started);
    let mut starting = true;
    // The state that waits for the start to finish.
    let mut held = None;
    loop {
        let mut pending = tokio::select! {
            () = &mut started, if starting => {
                starting = false;
                held.take()
            }
            changed = receiver.changed() => {
                if changed.is_err() {
                    return;
                }
                receiver.borrow_and_update().clone()
            }
            Some(()) = animate(port.as_mut(), &player, shown.as_ref().map(|(_, at)| *at)) => {
                shown.take().map(|(state, _)| state)
            }
        };
        while let Some(state) = pending.take() {
            shown = None;
            let revision = state.revision;
            let view = DisplayView::from_state(&state);
            let blank = matches!(view, DisplayView::Standby);
            // A blank panel is a legitimate view, not a fault -- standby is
            // supposed to look like a dead screen.  Logged so the two cases
            // can be told apart from the journal alone.
            tracing::debug!(revision, blank, ?view, "presenting");
            if starting && waits_for_start(&state, &view) {
                held = Some(state);
                break;
            }
            starting = false;
            let now = Instant::now();
            port.set_brightness(brightness(&state, &view)).await;
            player.set_view(view, now);
            let result = if blank {
                port.blank().await
            } else {
                port.show(player.frame(now), None).await
            };
            let failed = result.is_err();
            if let Err(error) = &result {
                if failing {
                    tracing::debug!(revision, %error, backoff_ms = backoff.as_millis(), "present failed");
                } else {
                    tracing::warn!(
                        revision,
                        %error,
                        backoff_ms = backoff.as_millis(),
                        "present failed; further failures are logged at debug until one succeeds"
                    );
                    failing = true;
                }
            }
            if coordinator
                .send(Event::DisplayPresented {
                    revision,
                    blank,
                    result: result.map_err(|error| effect_error(&error)),
                })
                .await
                .is_err()
            {
                return;
            }
            if !failed {
                if failing {
                    tracing::info!(revision, "display recovered");
                    failing = false;
                }
                backoff = initial_backoff;
                shown = Some((state, now));
                break;
            }

            let delay = tokio::time::sleep(backoff);
            tokio::pin!(delay);
            loop {
                tokio::select! {
                    () = &mut delay => break,
                    changed = receiver.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let latest = receiver.borrow_and_update().clone();
                        pending.clone_from(&latest);
                    }
                }
            }
            if pending.is_none() {
                pending = Some(state);
            }
            backoff = backoff.saturating_mul(2).min(max_backoff);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use libretouch_ctrl_core::{AdapterStatus, DegradedReason, PositionAnchor, TrackMetadata};

    use super::*;
    use crate::ports::NoopPorts;

    #[test]
    fn a_view_takes_the_most_urgent_part_of_the_state() {
        let mut state = DeviceState {
            operating_mode: OperatingMode::Active,
            playback: PlaybackMirror {
                connected: true,
                volume: 2.0,
                active_source: Some("radio".into()),
                metadata: TrackMetadata::default(),
                ..PlaybackMirror::default()
            },
            ..DeviceState::default()
        };
        assert!(matches!(
            DisplayView::from_state(&state),
            DisplayView::Active { volume_percent: 100, source, title, artist, .. }
                if source == "radio" && title.is_empty() && artist.is_empty()
        ));
        state
            .playback
            .available_sources
            .insert("radio".into(), "Internet Radio".into());
        assert!(matches!(
            DisplayView::from_state(&state),
            DisplayView::Active { source, .. } if source == "Internet Radio"
        ));
        state
            .degraded
            .insert(Subsystem::Bluetooth, DegradedReason::unavailable("fault"));
        assert!(matches!(
            DisplayView::from_state(&state),
            DisplayView::Active { .. }
        ));
        state
            .degraded
            .insert(Subsystem::Amplifier, DegradedReason::unavailable("fault"));
        assert!(matches!(
            DisplayView::from_state(&state),
            DisplayView::Degraded { subsystem, .. } if subsystem == "Amplifier"
        ));
        state.bluetooth_pairing_window = Some(libretouch_ctrl_core::OperationId(11));
        assert_eq!(
            DisplayView::from_state(&state),
            DisplayView::BluetoothPairingReady
        );
        state.bluetooth_pairing = Some(libretouch_ctrl_core::BluetoothPairingSession {
            operation: libretouch_ctrl_core::OperationId(10),
            passkey: libretouch_ctrl_core::PairingCode::new("654321".into()).unwrap(),
        });
        assert_eq!(
            DisplayView::from_state(&state),
            DisplayView::BluetoothPairing {
                passkey: "654321".into()
            }
        );
        state.confirmation = Some(libretouch_ctrl_core::ConfirmationSession {
            id: "e".into(),
            name: "Kitchen laptop".into(),
            code: libretouch_ctrl_core::PairingCode::new("123456".into()).unwrap(),
        });
        assert_eq!(
            DisplayView::from_state(&state),
            DisplayView::Confirm {
                name: "Kitchen laptop".into(),
                code: "123456".into()
            }
        );
    }

    #[test]
    fn the_night_dims_everything_but_a_code_for_a_phone() {
        let mut state = DeviceState::default();
        state.night.brightness = 20;
        assert_eq!(brightness(&state, &DisplayView::Starting), 100);
        state.night_level = Some(100);
        assert_eq!(brightness(&state, &DisplayView::Starting), 20);
        let code = DisplayView::WifiSetup(WifiSetupView::Starting);
        assert_eq!(brightness(&state, &code), 100);
    }

    #[test]
    fn progress_goes_on_only_while_playing() {
        let second = Duration::from_secs(1);
        let mut playback = PlaybackMirror {
            status: PlaybackStatus::Playing,
            position: Some(PositionAnchor {
                position: second * 50,
                observed_at: second * 3,
            }),
            ..PlaybackMirror::default()
        };
        assert_eq!(Progress::from_playback(&playback), None, "a stream");
        playback.metadata.duration = Some(second * 200);

        let start = crate::batahola::epoch() + second * 3;
        let progress = Progress::from_playback(&playback).unwrap();
        assert_eq!(progress.step(100, start), 25);
        assert_eq!(progress.step(100, start + second * 10), 30);
        assert_eq!(progress.step(100, start + second * 1000), 100);
        assert_eq!(progress.next_step(100, start + second * 1000), None);
        let mut now = start;
        for step in 26..=100 {
            let next = progress.next_step(100, now).unwrap();
            assert!(next > now);
            assert_eq!(progress.step(100, next), step);
            now = next;
        }

        playback.set_status(PlaybackStatus::Paused, second * 13);
        let progress = Progress::from_playback(&playback).unwrap();
        assert_eq!(progress.step(100, start + second * 500), 30);
        assert_eq!(progress.next_step(100, start), None);
    }

    #[derive(Clone, Debug, Default)]
    struct FakeDisplay {
        frames: Arc<Mutex<Vec<Frame>>>,
        times: Arc<Mutex<Vec<Option<Instant>>>>,
        blanks: Arc<Mutex<usize>>,
        brightness: Arc<Mutex<Vec<u8>>>,
        results: Arc<Mutex<VecDeque<Result<(), DisplayError>>>>,
    }

    #[async_trait]
    impl DisplayPort for FakeDisplay {
        async fn show(&mut self, frame: Frame, at: Option<Instant>) -> Result<(), DisplayError> {
            self.frames.lock().unwrap().push(frame);
            self.times.lock().unwrap().push(at);
            self.results.lock().unwrap().pop_front().unwrap_or(Ok(()))
        }

        async fn blank(&mut self) -> Result<(), DisplayError> {
            *self.blanks.lock().unwrap() += 1;
            self.results.lock().unwrap().pop_front().unwrap_or(Ok(()))
        }

        async fn set_brightness(&mut self, percent: u8) {
            self.brightness.lock().unwrap().push(percent);
        }
    }

    #[tokio::test]
    async fn splash_is_shown_before_any_state_and_survives_a_standby_boot() {
        // The case the splash exists for: the device comes up in standby, so
        // every state-driven view is blank. Without the splash the panel
        // would show nothing at all from boot onwards, which is exactly what
        // a dead display looks like.
        let fake = FakeDisplay::default();
        let observed = fake.clone();
        let (queue, receiver) = DisplayQueue::new();
        let (coordinator, coordinator_task) = crate::coordinator::spawn(
            16,
            libretouch_ctrl_core::Policy::default(),
            Arc::new(NoopPorts),
        );
        let worker = tokio::spawn(run_worker(
            Box::new(fake),
            receiver,
            coordinator.clone(),
            Duration::from_millis(1),
            Duration::from_millis(2),
            Duration::from_millis(20),
            std::future::ready(()),
        ));

        queue.enqueue(DeviceState {
            revision: 1,
            operating_mode: OperatingMode::Standby,
            ..DeviceState::default()
        });

        // Still inside the splash window: the frame drawn is the splash, and
        // the standby blank has not been applied yet.
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(observed.frames.lock().unwrap().len(), 1);
        assert_eq!(*observed.blanks.lock().unwrap(), 0);

        // After it expires, normal state rendering resumes and standby blanks.
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(*observed.blanks.lock().unwrap(), 1);
        assert_eq!(observed.frames.lock().unwrap().len(), 1);

        drop(queue);
        worker.await.unwrap();
        coordinator.shutdown().await.unwrap();
        coordinator_task.await.unwrap();
    }

    #[tokio::test]
    async fn standby_waits_for_the_start_but_not_for_a_button() {
        for pressed in [false, true] {
            let fake = FakeDisplay::default();
            let observed = fake.clone();
            let (queue, receiver) = DisplayQueue::new();
            let (coordinator, coordinator_task) = crate::coordinator::spawn(
                16,
                libretouch_ctrl_core::Policy::default(),
                Arc::new(NoopPorts),
            );
            let (finish, finished) = tokio::sync::oneshot::channel::<()>();
            let worker = tokio::spawn(run_worker(
                Box::new(fake),
                receiver,
                coordinator.clone(),
                Duration::from_millis(1),
                Duration::from_millis(2),
                Duration::ZERO,
                async {
                    let _ = finished.await;
                },
            ));
            let show = async |revision, operating_mode| {
                queue.enqueue(DeviceState {
                    revision,
                    operating_mode,
                    ..DeviceState::default()
                });
                tokio::time::sleep(Duration::from_millis(10)).await;
            };

            show(1, OperatingMode::Starting).await;
            let operation = libretouch_ctrl_core::OperationId(1);
            show(1, OperatingMode::EnteringStandby { operation }).await;
            show(1, OperatingMode::Standby).await;
            assert_eq!(*observed.blanks.lock().unwrap(), 0);
            assert!(observed.frames.lock().unwrap().is_empty());
            if pressed {
                show(2, OperatingMode::Active).await;
                assert_eq!(observed.frames.lock().unwrap().len(), 1);
                show(3, OperatingMode::Standby).await;
                assert_eq!(*observed.blanks.lock().unwrap(), 1);
            }
            finish.send(()).ok();
            tokio::time::sleep(Duration::from_millis(10)).await;
            assert_eq!(*observed.blanks.lock().unwrap(), 1);

            drop(queue);
            worker.await.unwrap();
            coordinator.shutdown().await.unwrap();
            coordinator_task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn queue_coalesces_to_newest_revision_and_blanks_standby() {
        let fake = FakeDisplay::default();
        let observed = fake.clone();
        let (queue, receiver) = DisplayQueue::new();
        let (coordinator, coordinator_task) = crate::coordinator::spawn(
            16,
            libretouch_ctrl_core::Policy::default(),
            Arc::new(NoopPorts),
        );
        let worker = tokio::spawn(run_worker(
            Box::new(fake),
            receiver,
            coordinator.clone(),
            Duration::from_millis(1),
            Duration::from_millis(2),
            // No splash: these exercise the state loop, and a real splash
            // duration would only add dead time before the first frame.
            Duration::ZERO,
            std::future::ready(()),
        ));
        for revision in 1..=3 {
            let state = DeviceState {
                revision,
                operating_mode: OperatingMode::Active,
                ..DeviceState::default()
            };
            queue.enqueue(state);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(observed.frames.lock().unwrap().len(), 1);

        let standby = DeviceState {
            revision: 4,
            operating_mode: OperatingMode::Standby,
            ..DeviceState::default()
        };
        queue.enqueue(standby);
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(*observed.blanks.lock().unwrap(), 1);

        drop(queue);
        worker.await.unwrap();
        coordinator.shutdown().await.unwrap();
        coordinator_task.await.unwrap();
    }

    #[tokio::test]
    async fn connector_loss_is_retried_with_the_same_latest_frame() {
        let fake = FakeDisplay::default();
        fake.results.lock().unwrap().extend([
            Err(DisplayError::Unavailable("connector lost".into())),
            Ok(()),
        ]);
        let observed = fake.clone();
        let (queue, receiver) = DisplayQueue::new();
        let (coordinator, coordinator_task) = crate::coordinator::spawn(
            16,
            libretouch_ctrl_core::Policy::default(),
            Arc::new(NoopPorts),
        );
        let worker = tokio::spawn(run_worker(
            Box::new(fake),
            receiver,
            coordinator.clone(),
            Duration::from_millis(1),
            Duration::from_millis(2),
            // No splash: these exercise the state loop, and a real splash
            // duration would only add dead time before the first frame.
            Duration::ZERO,
            std::future::ready(()),
        ));
        queue.enqueue(DeviceState {
            revision: 1,
            operating_mode: OperatingMode::Active,
            ..DeviceState::default()
        });
        tokio::time::timeout(Duration::from_millis(100), async {
            loop {
                if observed.frames.lock().unwrap().len() == 2 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("display did not retry after connector loss");

        drop(queue);
        worker.await.unwrap();
        coordinator.shutdown().await.unwrap();
        coordinator_task.await.unwrap();
    }

    #[tokio::test]
    async fn a_long_title_moves_and_a_lost_display_gets_the_state_again() {
        let fake = FakeDisplay::default();
        // The state, one step of the title, and a step that fails.
        fake.results.lock().unwrap().extend([
            Ok(()),
            Ok(()),
            Err(DisplayError::Unavailable("server gone".into())),
        ]);
        let observed = fake.clone();
        let (queue, receiver) = DisplayQueue::new();
        let (coordinator, coordinator_task) = crate::coordinator::spawn(
            16,
            libretouch_ctrl_core::Policy::default(),
            Arc::new(NoopPorts),
        );
        let worker = tokio::spawn(run_worker(
            Box::new(fake),
            receiver,
            coordinator.clone(),
            Duration::from_millis(1),
            Duration::from_millis(2),
            Duration::ZERO,
            std::future::ready(()),
        ));
        let mut state = DeviceState {
            revision: 1,
            operating_mode: OperatingMode::Active,
            ..DeviceState::default()
        };
        state.playback.metadata.title = Some("A title that is far too long".into());
        queue.enqueue(state);
        tokio::time::sleep(Duration::from_millis(1900)).await;
        {
            // Now, two steps ahead of time, and again now after the failure.
            let times = observed.times.lock().unwrap();
            let sent = Instant::now();
            assert_eq!(times[0], None);
            let step = times[2].unwrap() - times[1].unwrap();
            assert_eq!(step, Duration::from_millis(35));
            assert_eq!(times[3], None);
            assert_eq!(times[4], times[1]);
            assert!(times[5..].iter().all(|at| at.unwrap() < sent + AHEAD));
            let frames = observed.frames.lock().unwrap();
            assert_ne!(frames[0], frames[1]);
            assert_eq!(frames[4], frames[1]);
        }

        drop(queue);
        worker.await.unwrap();
        coordinator.shutdown().await.unwrap();
        coordinator_task.await.unwrap();
    }

    #[test]
    fn a_station_that_says_what_it_plays_takes_the_place_of_the_source() {
        let mut state = DeviceState {
            operating_mode: OperatingMode::Active,
            ..DeviceState::default()
        };
        let playback = &mut state.playback;
        playback.active_source = Some("radio".into());
        playback
            .available_sources
            .insert("radio".into(), "Internet Radio".into());
        playback.metadata.title = Some("Bayern 3".into());
        let shown = |state: &DeviceState| match DisplayView::from_state(state) {
            DisplayView::Active {
                source,
                title,
                artist,
                ..
            } => [title, artist, source],
            other => panic!("{other:?}"),
        };
        assert_eq!(shown(&state), ["Bayern 3", "", "Internet Radio"]);
        state.playback.metadata.title = Some("Song".into());
        state.playback.metadata.artist = Some("Band".into());
        state.playback.metadata.station = Some("Bayern 3".into());
        assert_eq!(shown(&state), ["Song", "Band", "Bayern 3"]);
    }

    #[test]
    fn display_failure_maps_to_stable_status() {
        // `Busy` used to live here for DRM master contention with the boot
        // splash. That cannot happen now that libretouch-displayd owns the
        // panel for the lifetime of the system, so the remaining failure is
        // simply "the server is not reachable".
        let error = effect_error(&DisplayError::Unavailable("displayd not up".into()));
        assert_eq!(error.code, "unavailable");
        let status = AdapterStatus::Unavailable(error);
        assert!(matches!(status, AdapterStatus::Unavailable(_)));
    }
}
