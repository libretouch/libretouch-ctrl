use std::time::Duration;

use libretouch_ctrl_core::{
    AdapterStatus, AmplifierState, BataholaCommand, BluetoothDevice, Command, CommandOrigin,
    DegradedReason, DeviceState, DisplayState, Effect, EffectError, Event, OperatingMode,
    OperationId, PlaybackMirror, PlaybackStatus, Policy, Preset, PresetSlot, Subsystem,
    VolumeDirection, WakeCause, WifiSetupMethod, WifiSetupView, reduce,
};

fn policy() -> Policy {
    Policy {
        idle_timeout: Duration::from_secs(30),
        volume_step: 0.1,
        bluetooth_pairing_window: Duration::from_mins(1),
        confirmation_window: Duration::from_mins(1),
    }
}

fn active(status: PlaybackStatus) -> DeviceState {
    DeviceState {
        operating_mode: OperatingMode::Active,
        playback: PlaybackMirror {
            connected: true,
            status,
            volume: 0.5,
            ..PlaybackMirror::default()
        },
        amplifier: AmplifierState::Active,
        amplifier_output_state: AmplifierState::Active,
        display: DisplayState::Visible,
        ..DeviceState::default()
    }
}

/// Active with nothing playing, so with the idle timer running.
fn idle() -> DeviceState {
    DeviceState {
        idle_armed: true,
        ..active(PlaybackStatus::Stopped)
    }
}

fn command(
    state: DeviceState,
    command: Command,
    origin: CommandOrigin,
) -> libretouch_ctrl_core::Reduction {
    reduce(state, Event::Command { command, origin }, policy())
}

fn operation(state: &DeviceState) -> OperationId {
    match state.operating_mode {
        OperatingMode::EnteringStandby { operation }
        | OperatingMode::LeavingStandby { operation, .. } => operation,
        _ => panic!("state is not transitioning"),
    }
}

fn observed_at_startup(status: PlaybackStatus) -> libretouch_ctrl_core::Reduction {
    let playback = PlaybackMirror {
        connected: true,
        status,
        ..PlaybackMirror::default()
    };
    reduce(
        DeviceState::default(),
        Event::PlaybackObserved(playback),
        policy(),
    )
}

fn armed_for(effects: &[Effect]) -> Option<Duration> {
    effects.iter().rev().find_map(|effect| match effect {
        Effect::ArmIdleTimer { deadline, .. } => Some(*deadline),
        _ => None,
    })
}

#[test]
fn a_booted_device_goes_to_standby() {
    for status in [PlaybackStatus::Stopped, PlaybackStatus::Paused] {
        let result = observed_at_startup(status);
        let operation = operation(&result.state);
        assert!(
            result
                .effects
                .contains(&Effect::Batahola(BataholaCommand::Suspend { operation }))
        );
        assert!(!result.state.idle_armed);
    }
}

#[test]
fn a_device_that_plays_at_startup_stays_on() {
    let result = observed_at_startup(PlaybackStatus::Playing);
    assert_eq!(result.state.operating_mode, OperatingMode::Active);
    assert!(
        result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::SetAmplifierStandby { standby: false, .. }))
    );
    assert!(!result.state.idle_armed);
}

#[test]
fn a_wake_with_nothing_to_play_starts_the_idle_time() {
    let mut state = active(PlaybackStatus::Stopped);
    state.operating_mode = OperatingMode::Standby;
    state.playback.suspended = true;
    let result = command(state, Command::SetActive(true), CommandOrigin::Bus);
    let operation = operation(&result.state);
    let result = reduce(
        result.state,
        Event::AmplifierSet {
            operation,
            standby: false,
            result: Ok(()),
        },
        policy(),
    );
    // The observation comes first, the reply completes the wake.
    let mut playback = result.state.playback.clone();
    playback.suspended = false;
    let result = reduce(result.state, Event::PlaybackObserved(playback), policy());
    assert_eq!(armed_for(&result.effects), None);
    let result = reduce(
        result.state,
        Event::BataholaResumed {
            operation,
            result: Ok(()),
        },
        policy(),
    );
    assert_eq!(result.state.operating_mode, OperatingMode::Active);
    assert_eq!(armed_for(&result.effects), Some(Duration::from_secs(30)));
}

#[test]
fn a_key_press_starts_the_idle_time_again() {
    let first = reduce(active(PlaybackStatus::Paused), Event::Activity, policy());
    let second = reduce(first.state.clone(), Event::Activity, policy());
    assert!(second.state.idle_armed);
    assert!(second.state.idle_generation > first.state.idle_generation);
    assert!(armed_for(&second.effects).is_some());
}

#[test]
fn the_time_until_standby_is_validated_persisted_and_applied() {
    let idle = reduce(active(PlaybackStatus::Stopped), Event::Activity, policy());
    let set =
        |state, seconds| command(state, Command::SetStandbyAfter(seconds), CommandOrigin::Bus);

    let longer = set(idle.state, 1800);
    assert!(
        longer
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::Persist(p) if p.standby_after == Some(1800)))
    );
    assert_eq!(armed_for(&longer.effects), Some(Duration::from_mins(30)));

    let never = set(longer.state, 0);
    assert_eq!(never.state.standby_after, Some(0));
    assert!(!never.state.idle_armed);
    assert_eq!(armed_for(&never.effects), None);

    for bad in [1, 59, 86_401] {
        assert_eq!(set(never.state.clone(), bad).state.standby_after, Some(0));
    }
}

#[test]
fn a_loaded_time_until_standby_replaces_the_configured_one() {
    let idle = reduce(active(PlaybackStatus::Stopped), Event::Activity, policy());
    let loaded = reduce(
        idle.state,
        Event::PersistentLoaded(Box::new(libretouch_ctrl_core::PersistentState {
            standby_after: Some(3600),
            ..Default::default()
        })),
        policy(),
    );
    assert_eq!(armed_for(&loaded.effects), Some(Duration::from_hours(1)));
}

#[test]
fn bluetooth_passkey_closes_only_its_current_operation() {
    let passkey = libretouch_ctrl_core::PairingCode::new("123456".into()).unwrap();
    let result = reduce(
        active(PlaybackStatus::Stopped),
        Event::BluetoothPairingOpened {
            operation: OperationId(17),
            passkey,
        },
        policy(),
    );
    assert_eq!(
        result
            .state
            .bluetooth_pairing
            .as_ref()
            .unwrap()
            .passkey
            .expose(),
        "123456"
    );

    let stale = reduce(
        result.state,
        Event::BluetoothPairingClosed {
            operation: OperationId(16),
        },
        policy(),
    );
    assert!(stale.state.bluetooth_pairing.is_some());

    let closed = reduce(
        stale.state,
        Event::BluetoothPairingClosed {
            operation: OperationId(17),
        },
        policy(),
    );
    assert!(closed.state.bluetooth_pairing.is_none());
}

#[test]
fn keypad_and_authenticated_api_commands_open_the_sixty_second_bluetooth_window() {
    let opened = command(
        active(PlaybackStatus::Stopped),
        Command::BeginBluetoothPairing,
        CommandOrigin::Keypad,
    );
    let operation = opened.state.bluetooth_pairing_window.unwrap();
    assert!(opened.effects.contains(&Effect::OpenBluetoothPairing {
        operation,
        duration: Duration::from_mins(1),
    }));

    let api = command(
        active(PlaybackStatus::Stopped),
        Command::BeginBluetoothPairing,
        CommandOrigin::Api {
            client_id: "owner".into(),
        },
    );
    assert!(api.state.bluetooth_pairing_window.is_some());

    let remote = command(idle(), Command::BeginBluetoothPairing, CommandOrigin::Ir);
    assert!(remote.state.bluetooth_pairing_window.is_none());
    assert!(remote.effects.is_empty());

    let closed = reduce(
        DeviceState {
            bluetooth_pairing: Some(libretouch_ctrl_core::BluetoothPairingSession {
                operation: OperationId(99),
                passkey: libretouch_ctrl_core::PairingCode::new("123456".into()).unwrap(),
            }),
            ..opened.state
        },
        Event::BluetoothPairingWindowClosed { operation },
        policy(),
    );
    assert!(closed.state.bluetooth_pairing_window.is_none());
    assert!(closed.state.bluetooth_pairing.is_none());
}

#[test]
fn physical_non_power_key_closes_bluetooth_window_without_running_its_action() {
    let opened = command(
        active(PlaybackStatus::Stopped),
        Command::BeginBluetoothPairing,
        CommandOrigin::Keypad,
    );
    let operation = opened.state.bluetooth_pairing_window.unwrap();
    let cancelled = command(
        opened.state,
        Command::AdjustVolume(libretouch_ctrl_core::VolumeDirection::Up),
        CommandOrigin::Keypad,
    );

    assert!(cancelled.state.bluetooth_pairing_window.is_none());
    assert!(
        cancelled
            .effects
            .contains(&Effect::CloseBluetoothPairing { operation })
    );
    assert!(
        !cancelled
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::Batahola(BataholaCommand::SetVolume(_))))
    );
}

#[test]
fn repeated_bluetooth_long_press_restarts_the_window() {
    let first = command(
        active(PlaybackStatus::Stopped),
        Command::BeginBluetoothPairing,
        CommandOrigin::Keypad,
    );
    let first_operation = first.state.bluetooth_pairing_window.unwrap();
    let second = command(
        first.state,
        Command::BeginBluetoothPairing,
        CommandOrigin::Keypad,
    );
    let second_operation = second.state.bluetooth_pairing_window.unwrap();

    assert_ne!(first_operation, second_operation);
    assert!(second.effects.contains(&Effect::CloseBluetoothPairing {
        operation: first_operation,
    }));
    assert!(second.effects.contains(&Effect::OpenBluetoothPairing {
        operation: second_operation,
        duration: Duration::from_mins(1),
    }));
}

#[test]
fn standby_waits_for_command_snapshot_then_amplifier() {
    let result = command(
        active(PlaybackStatus::Playing),
        Command::SetActive(false),
        CommandOrigin::Keypad,
    );
    let operation = operation(&result.state);
    assert_eq!(
        result.effects,
        vec![
            Effect::CancelIdleTimer { generation: 1 },
            // No Pause: Batahola's Suspend fades into pause itself.
            Effect::Batahola(BataholaCommand::Suspend { operation }),
            Effect::Render,
        ]
    );

    let result = reduce(
        result.state,
        Event::BataholaSuspended {
            operation,
            result: Ok(()),
        },
        policy(),
    );
    assert!(
        !result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::SetAmplifierStandby { .. }))
    );

    let mut playback = result.state.playback.clone();
    playback.suspended = true;
    playback.status = PlaybackStatus::Paused;
    let result = reduce(result.state, Event::PlaybackObserved(playback), policy());
    assert!(result.effects.contains(&Effect::SetAmplifierStandby {
        operation,
        standby: true
    }));

    let result = reduce(
        result.state,
        Event::AmplifierSet {
            operation,
            standby: true,
            result: Ok(()),
        },
        policy(),
    );
    assert_eq!(result.state.operating_mode, OperatingMode::Standby);
    assert_eq!(result.state.amplifier, AmplifierState::Standby);
    assert_eq!(result.state.display, DisplayState::Visible);
    let revision = result.state.revision;
    let displayed = reduce(
        result.state,
        Event::DisplayPresented {
            revision,
            blank: true,
            result: Ok(()),
        },
        policy(),
    );
    assert_eq!(displayed.state.display, DisplayState::Blank);
}

#[test]
fn stale_display_completion_does_not_mutate_current_state() {
    let mut state = active(PlaybackStatus::Paused);
    state.revision = 12;
    let result = reduce(
        state,
        Event::DisplayPresented {
            revision: 11,
            blank: true,
            result: Ok(()),
        },
        policy(),
    );
    assert_eq!(result.state.display, DisplayState::Visible);
    assert!(result.effects.is_empty());
}

#[test]
fn standby_is_idempotent_and_suspend_failure_returns_active() {
    let first = command(
        active(PlaybackStatus::Paused),
        Command::SetActive(false),
        CommandOrigin::Ir,
    );
    let operation = operation(&first.state);
    let repeated = command(first.state, Command::SetActive(false), CommandOrigin::Ir);
    assert!(repeated.effects.is_empty());
    let failed = reduce(
        repeated.state,
        Event::BataholaSuspended {
            operation,
            result: Err(EffectError::unavailable("bus lost")),
        },
        policy(),
    );
    assert_eq!(failed.state.operating_mode, OperatingMode::Active);
    assert!(
        failed
            .state
            .degraded
            .contains_key(&libretouch_ctrl_core::Subsystem::Batahola)
    );
}

#[test]
fn stale_operation_results_do_nothing() {
    let transitioning = command(
        active(PlaybackStatus::Paused),
        Command::SetActive(false),
        CommandOrigin::Keypad,
    );
    let before = transitioning.state.clone();
    let stale = reduce(
        before.clone(),
        Event::BataholaSuspended {
            operation: OperationId(999),
            result: Ok(()),
        },
        policy(),
    );
    assert_eq!(stale.state, before);
    assert!(stale.effects.is_empty());
}

#[test]
fn wake_activates_amplifier_before_resume_and_is_idempotent() {
    let mut state = active(PlaybackStatus::Paused);
    state.operating_mode = OperatingMode::Standby;
    state.playback.suspended = true;
    state.amplifier = AmplifierState::Standby;
    let result = command(state, Command::SetActive(true), CommandOrigin::Keypad);
    let operation = operation(&result.state);
    assert!(result.effects.contains(&Effect::SetAmplifierStandby {
        operation,
        standby: false
    }));
    assert!(
        !result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::Batahola(BataholaCommand::Resume { .. })))
    );

    let result = reduce(
        result.state,
        Event::AmplifierSet {
            operation,
            standby: false,
            result: Ok(()),
        },
        policy(),
    );
    assert!(
        result
            .effects
            .contains(&Effect::Batahola(BataholaCommand::Resume { operation }))
    );
    let repeated = command(
        result.state,
        Command::SetActive(true),
        CommandOrigin::Keypad,
    );
    assert!(repeated.effects.is_empty());
}

#[test]
fn wake_finishes_only_after_resume_and_unsuspended_observation() {
    let mut state = active(PlaybackStatus::Paused);
    state.operating_mode = OperatingMode::Standby;
    state.playback.suspended = true;
    let started = command(
        state,
        Command::SetActive(true),
        CommandOrigin::Api {
            client_id: "owner".into(),
        },
    );
    let operation = operation(&started.state);
    let amp = reduce(
        started.state,
        Event::AmplifierSet {
            operation,
            standby: false,
            result: Ok(()),
        },
        policy(),
    );
    let resumed = reduce(
        amp.state,
        Event::BataholaResumed {
            operation,
            result: Ok(()),
        },
        policy(),
    );
    assert!(matches!(
        resumed.state.operating_mode,
        OperatingMode::LeavingStandby {
            cause: WakeCause::Api,
            ..
        }
    ));
    let mut playback = resumed.state.playback.clone();
    playback.suspended = false;
    let complete = reduce(resumed.state, Event::PlaybackObserved(playback), policy());
    assert_eq!(complete.state.operating_mode, OperatingMode::Active);
}

#[test]
fn amplifier_fault_stays_latched_across_standby_set_until_explicit_clear() {
    let started = command(
        active(PlaybackStatus::Paused),
        Command::SetActive(false),
        CommandOrigin::Keypad,
    );
    let operation = operation(&started.state);
    let suspended = reduce(
        started.state,
        Event::BataholaSuspended {
            operation,
            result: Ok(()),
        },
        policy(),
    );
    let mut playback = suspended.state.playback.clone();
    playback.suspended = true;
    let pending = reduce(suspended.state, Event::PlaybackObserved(playback), policy());
    let fault = reduce(pending.state, Event::AmplifierFaultObserved(true), policy());
    let set = reduce(
        fault.state,
        Event::AmplifierSet {
            operation,
            standby: true,
            result: Ok(()),
        },
        policy(),
    );
    assert_eq!(set.state.operating_mode, OperatingMode::Standby);
    assert!(set.state.amplifier_fault_asserted);
    assert_eq!(set.state.amplifier, AmplifierState::Fault);

    let cleared = reduce(set.state, Event::AmplifierFaultObserved(false), policy());
    assert!(!cleared.state.amplifier_fault_asserted);
    assert_eq!(cleared.state.amplifier, AmplifierState::Standby);
}

#[test]
fn amplifier_fault_stays_latched_across_active_set_until_explicit_clear() {
    let mut state = active(PlaybackStatus::Paused);
    state.operating_mode = OperatingMode::Standby;
    state.playback.suspended = true;
    state.amplifier = AmplifierState::Fault;
    state.amplifier_fault_asserted = true;
    let started = command(state, Command::SetActive(true), CommandOrigin::Keypad);
    let operation = operation(&started.state);
    let set = reduce(
        started.state,
        Event::AmplifierSet {
            operation,
            standby: false,
            result: Ok(()),
        },
        policy(),
    );
    assert_eq!(set.state.amplifier, AmplifierState::Fault);
    assert!(set.state.amplifier_fault_asserted);

    let cleared = reduce(set.state, Event::AmplifierFaultObserved(false), policy());
    assert_eq!(cleared.state.amplifier, AmplifierState::Active);
}

#[test]
fn amplifier_component_health_recovers_independently() {
    let mut state = active(PlaybackStatus::Paused);
    state.degraded.insert(
        Subsystem::Amplifier,
        DegradedReason::unavailable("standby output failed"),
    );
    state.degraded.insert(
        Subsystem::AmplifierFault,
        DegradedReason::unavailable("fault monitor failed"),
    );
    state.amplifier = AmplifierState::Unavailable;

    let monitor_recovered = reduce(
        state,
        Event::AdapterStatus {
            subsystem: Subsystem::AmplifierFault,
            status: AdapterStatus::Available,
        },
        policy(),
    );
    assert!(
        monitor_recovered
            .state
            .degraded
            .contains_key(&Subsystem::Amplifier)
    );
    assert!(
        !monitor_recovered
            .state
            .degraded
            .contains_key(&Subsystem::AmplifierFault)
    );
    assert_eq!(
        monitor_recovered.state.amplifier,
        AmplifierState::Unavailable
    );

    let operation = OperationId(42);
    let mut pending = monitor_recovered.state;
    pending.pending_amplifier = Some((operation, false));
    pending.degraded.insert(
        Subsystem::AmplifierFault,
        DegradedReason::unavailable("fault monitor failed again"),
    );
    let output_recovered = reduce(
        pending,
        Event::AmplifierSet {
            operation,
            standby: false,
            result: Ok(()),
        },
        policy(),
    );
    assert!(
        !output_recovered
            .state
            .degraded
            .contains_key(&Subsystem::Amplifier)
    );
    assert!(
        output_recovered
            .state
            .degraded
            .contains_key(&Subsystem::AmplifierFault)
    );
    assert_eq!(output_recovered.state.amplifier, AmplifierState::Active);
}

#[test]
fn plugin_wake_never_sends_resume_or_play() {
    let mut state = active(PlaybackStatus::Playing);
    state.operating_mode = OperatingMode::Standby;
    state.playback.suspended = false;
    state.amplifier = AmplifierState::Standby;
    let started = reduce(state, Event::SourceActivated, policy());
    let operation = operation(&started.state);
    let complete = reduce(
        started.state,
        Event::AmplifierSet {
            operation,
            standby: false,
            result: Ok(()),
        },
        policy(),
    );
    assert_eq!(complete.state.operating_mode, OperatingMode::Active);
    assert!(!complete.effects.iter().any(|effect| matches!(
        effect,
        Effect::Batahola(BataholaCommand::Resume { .. } | BataholaCommand::Play)
    )));
}

#[test]
fn plugin_wake_completes_on_the_amplifier_alone() {
    // Batahola grants a plugin's activation before it gets round to saying the
    // path is no longer suspended, and an older daemon never says so at all.
    // Either way the source is playing, so the wake must not hang on that
    // report — a device stuck mid-wake ignores the power button and never
    // arms its idle timer again.
    let mut state = active(PlaybackStatus::Playing);
    state.operating_mode = OperatingMode::Standby;
    state.playback.suspended = true;
    state.amplifier = AmplifierState::Standby;

    let started = reduce(state, Event::SourceActivated, policy());
    let operation = operation(&started.state);
    let complete = reduce(
        started.state,
        Event::AmplifierSet {
            operation,
            standby: false,
            result: Ok(()),
        },
        policy(),
    );

    assert_eq!(complete.state.operating_mode, OperatingMode::Active);
    assert_eq!(complete.state.display, DisplayState::Visible);
}

#[test]
fn a_device_woken_by_a_plugin_can_be_sent_back_to_standby() {
    let mut state = active(PlaybackStatus::Playing);
    state.operating_mode = OperatingMode::Standby;
    state.playback.suspended = true;
    state.amplifier = AmplifierState::Standby;

    let started = reduce(state, Event::SourceActivated, policy());
    let operation = operation(&started.state);
    let woken = reduce(
        started.state,
        Event::AmplifierSet {
            operation,
            standby: false,
            result: Ok(()),
        },
        policy(),
    );

    let standby = command(woken.state, Command::TogglePower, CommandOrigin::Keypad);
    assert!(matches!(
        standby.state.operating_mode,
        OperatingMode::EnteringStandby { .. }
    ));
    let OperatingMode::EnteringStandby { operation: suspend } = standby.state.operating_mode else {
        unreachable!("checked above");
    };
    assert!(
        standby
            .effects
            .contains(&Effect::Batahola(BataholaCommand::Suspend {
                operation: suspend
            }))
    );
    assert!(
        !standby
            .effects
            .contains(&Effect::Batahola(BataholaCommand::Pause)),
        "Suspend fades into pause; an abrupt Pause first would cut the audio"
    );
}

#[test]
fn a_press_while_entering_standby_wakes_the_device_afterwards() {
    for presses in 1..=2 {
        let mut state = active(PlaybackStatus::Stopped);
        state.operating_mode = OperatingMode::EnteringStandby {
            operation: OperationId(7),
        };
        state.pending_amplifier = Some((OperationId(7), true));
        for _ in 0..presses {
            state = command(state, Command::TogglePower, CommandOrigin::Keypad).state;
            assert!(matches!(
                state.operating_mode,
                OperatingMode::EnteringStandby { .. }
            ));
        }
        let done = reduce(
            state,
            Event::AmplifierSet {
                operation: OperationId(7),
                standby: true,
                result: Ok(()),
            },
            policy(),
        );
        if presses == 1 {
            assert!(matches!(
                done.state.operating_mode,
                OperatingMode::LeavingStandby { .. }
            ));
        } else {
            assert_eq!(done.state.operating_mode, OperatingMode::Standby);
        }
    }
}

#[test]
fn a_plugin_wake_that_finds_nothing_playing_re_arms_the_idle_timer() {
    // Otherwise a device woken by a source that immediately went quiet would
    // sit in active mode with the amplifier on until someone touched it.
    let mut state = active(PlaybackStatus::Stopped);
    state.operating_mode = OperatingMode::Standby;
    state.amplifier = AmplifierState::Standby;

    let started = reduce(state, Event::SourceActivated, policy());
    let operation = operation(&started.state);
    let complete = reduce(
        started.state,
        Event::AmplifierSet {
            operation,
            standby: false,
            result: Ok(()),
        },
        policy(),
    );

    assert!(complete.state.idle_armed);
    assert!(
        complete
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::ArmIdleTimer { .. }))
    );
}

#[test]
fn amplifier_wake_failure_remains_in_standby() {
    let mut state = active(PlaybackStatus::Paused);
    state.operating_mode = OperatingMode::Standby;
    state.playback.suspended = true;
    let started = command(state, Command::SetActive(true), CommandOrigin::Keypad);
    let operation = operation(&started.state);
    let failed = reduce(
        started.state,
        Event::AmplifierSet {
            operation,
            standby: false,
            result: Err(EffectError::unavailable("line missing")),
        },
        policy(),
    );
    assert_eq!(failed.state.operating_mode, OperatingMode::Standby);
    assert!(
        !failed
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::Batahola(BataholaCommand::Resume { .. })))
    );
}

#[test]
fn stale_idle_generation_is_ignored_and_current_generation_stands_by() {
    let mut state = active(PlaybackStatus::Stopped);
    state.idle_armed = true;
    state.idle_generation = 7;
    let stale_result = reduce(state, Event::IdleExpired { generation: 6 }, policy());
    assert_eq!(stale_result.state.operating_mode, OperatingMode::Active);
    assert!(stale_result.effects.is_empty());
    let current = reduce(
        stale_result.state,
        Event::IdleExpired { generation: 7 },
        policy(),
    );
    assert!(matches!(
        current.state.operating_mode,
        OperatingMode::EnteringStandby { .. }
    ));
}

#[test]
fn playback_activity_cancels_idle() {
    let mut state = active(PlaybackStatus::Stopped);
    state.idle_armed = true;
    state.idle_generation = 2;
    let mut playback = state.playback.clone();
    playback.status = PlaybackStatus::Playing;
    let result = reduce(state, Event::PlaybackObserved(playback), policy());
    assert!(!result.state.idle_armed);
    assert!(
        result
            .effects
            .contains(&Effect::CancelIdleTimer { generation: 3 })
    );
}

#[test]
fn api_and_key_transport_commands_have_identical_effects() {
    let api = command(
        active(PlaybackStatus::Stopped),
        Command::PlayPause,
        CommandOrigin::Api {
            client_id: "owner".into(),
        },
    );
    let key = command(
        active(PlaybackStatus::Stopped),
        Command::PlayPause,
        CommandOrigin::Keypad,
    );
    assert_eq!(api.effects, key.effects);
}

#[test]
fn volumes_are_finite_and_clamped_at_core_boundary() {
    let absolute = command(
        active(PlaybackStatus::Stopped),
        Command::SetVolume(5.0),
        CommandOrigin::Keypad,
    );
    assert!(
        absolute
            .effects
            .contains(&Effect::Batahola(BataholaCommand::SetVolume(1.0)))
    );
    let invalid = command(idle(), Command::SetVolume(f64::NAN), CommandOrigin::Keypad);
    assert!(invalid.effects.is_empty());
    let mut observed = PlaybackMirror {
        connected: true,
        volume: f64::INFINITY,
        ..PlaybackMirror::default()
    };
    observed.active_source = Some(String::new());
    let result = reduce(
        DeviceState::default(),
        Event::PlaybackObserved(observed),
        policy(),
    );
    assert!(result.state.playback.volume.abs() < f64::EPSILON);
    assert_eq!(result.state.playback.active_source, None);
}

#[test]
fn repeated_volume_adjustments_accumulate_before_io_completes() {
    let first = command(
        active(PlaybackStatus::Playing),
        Command::AdjustVolume(libretouch_ctrl_core::VolumeDirection::Up),
        CommandOrigin::Keypad,
    );
    let second = command(
        first.state,
        Command::AdjustVolume(libretouch_ctrl_core::VolumeDirection::Up),
        CommandOrigin::Keypad,
    );

    assert!((second.state.playback.volume - 0.7).abs() < f64::EPSILON);
    assert!(
        second
            .effects
            .contains(&Effect::Batahola(BataholaCommand::SetVolume(0.7)))
    );
}

#[test]
fn volume_keys_move_to_the_next_multiple_of_the_step() {
    use libretouch_ctrl_core::VolumeDirection::{Down, Up};
    let policy = Policy {
        volume_step: 0.05,
        ..policy()
    };
    for (volume, direction, expected) in [
        (0.32, Up, 0.35),
        (0.32, Down, 0.3),
        (0.34, Up, 0.35),
        (0.3, Up, 0.35),
        (0.3, Down, 0.25),
        // 30 % as a player with 127 volume steps reports it.
        (38.0 / 127.0, Up, 0.35),
        (38.0 / 127.0, Down, 0.25),
        (0.03, Down, 0.0),
        (0.0, Down, 0.0),
        (0.98, Up, 1.0),
        (1.0, Up, 1.0),
        (1.0, Down, 0.95),
    ] {
        let mut state = active(PlaybackStatus::Playing);
        state.playback.volume = volume;
        let result = reduce(
            state,
            Event::Command {
                origin: CommandOrigin::Keypad,
                command: Command::AdjustVolume(direction),
            },
            policy,
        );
        assert!(
            result
                .effects
                .contains(&Effect::Batahola(BataholaCommand::SetVolume(expected))),
            "{volume} {direction:?}: {:?}",
            result.effects
        );
    }
}

#[test]
fn stale_volume_reflections_do_not_overwrite_the_newest_local_target() {
    let first = command(
        active(PlaybackStatus::Playing),
        Command::SetVolume(0.2),
        CommandOrigin::Keypad,
    );
    let second = command(first.state, Command::SetVolume(0.3), CommandOrigin::Keypad);
    let mut stale = second.state.playback.clone();
    stale.volume = 0.2;
    let reflected = reduce(second.state, Event::PlaybackObserved(stale), policy());

    assert!((reflected.state.playback.volume - 0.3).abs() < f64::EPSILON);
    assert!(reflected.state.pending_volume.is_some());

    let mut acknowledged = reflected.state.playback.clone();
    acknowledged.volume = 38.0 / 127.0;
    let acknowledged = reduce(
        reflected.state,
        Event::PlaybackObserved(acknowledged),
        policy(),
    );
    assert!(acknowledged.state.pending_volume.is_none());
}

#[test]
fn preset_assignment_is_validated_persisted_and_retained_for_activation() {
    let preset = Preset {
        source_id: "missing-source".into(),
        item_id: "opaque-item".into(),
        title: Some("Station".into()),
        subtitle: None,
        artwork: None,
    };
    let slot = PresetSlot::new(1).unwrap();
    let assigned = command(
        active(PlaybackStatus::Stopped),
        Command::AssignPreset {
            slot,
            preset: preset.clone(),
        },
        CommandOrigin::Api {
            client_id: "owner".into(),
        },
    );
    assert_eq!(assigned.state.presets[0], Some(preset.clone()));
    assert!(
        assigned
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::Persist(_)))
    );

    let selected = command(
        assigned.state,
        Command::SelectPreset(slot),
        CommandOrigin::Keypad,
    );
    assert!(
        selected
            .effects
            .contains(&Effect::Batahola(BataholaCommand::ActivateSourceItem {
                source_id: preset.source_id,
                item_id: preset.item_id,
            }))
    );
}

#[test]
fn presets_are_swapped_also_with_an_empty_slot() {
    let mut state = active(PlaybackStatus::Stopped);
    let preset = |item: &str| Preset {
        source_id: "radio".into(),
        item_id: item.into(),
        title: None,
        subtitle: None,
        artwork: None,
    };
    state.presets[0] = Some(preset("a"));
    state.presets[1] = Some(preset("b"));
    let swap = |state, one, other| {
        command(
            state,
            Command::SwapPresets(
                PresetSlot::new(one).unwrap(),
                PresetSlot::new(other).unwrap(),
            ),
            CommandOrigin::Api {
                client_id: "owner".into(),
            },
        )
    };
    let items = |state: &DeviceState| {
        state
            .presets
            .iter()
            .map(|preset| {
                preset
                    .as_ref()
                    .map_or("-", |preset| &preset.item_id)
                    .to_owned()
            })
            .collect::<String>()
    };
    let persists = |effects: &[Effect]| {
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Persist(_)))
    };
    let swapped = swap(state, 1, 2);
    assert_eq!(items(&swapped.state), "ba----");
    assert!(persists(&swapped.effects));
    let moved = swap(swapped.state, 6, 1);
    assert_eq!(items(&moved.state), "-a---b");
    assert!(!persists(&swap(moved.state, 2, 2).effects));
}

#[test]
fn a_preset_gets_the_picture_of_what_it_plays() {
    let mut state = active(PlaybackStatus::Playing);
    let preset = |item: &str| Preset {
        source_id: "radio".into(),
        item_id: item.into(),
        title: None,
        subtitle: None,
        artwork: None,
    };
    state.presets[0] = Some(preset("a"));
    state.presets[1] = Some(preset("b"));
    let mut playback = state.playback.clone();
    playback.active_source = Some("radio".into());
    playback.metadata.track_id = Some("a".into());
    playback.metadata.art_url = Some("http://a/logo.png".into());
    let persists = |effects: &[Effect]| {
        effects
            .iter()
            .filter(|effect| matches!(effect, Effect::Persist(_)))
            .count()
    };

    let learned = reduce(state, Event::PlaybackObserved(playback.clone()), policy());
    let artwork = |slot: usize| {
        learned.state.presets[slot]
            .as_ref()
            .unwrap()
            .artwork
            .clone()
    };
    assert_eq!(artwork(0).as_deref(), Some("http://a/logo.png"));
    assert_eq!(artwork(1), None);
    assert_eq!(persists(&learned.effects), 1);

    // Once is enough, and a moment without a picture does not lose it.
    let again = reduce(
        learned.state.clone(),
        Event::PlaybackObserved(playback.clone()),
        policy(),
    );
    assert_eq!(persists(&again.effects), 0);
    playback.metadata.art_url = None;
    let without = reduce(
        again.state,
        Event::PlaybackObserved(playback.clone()),
        policy(),
    );
    assert_eq!(without.state.presets, learned.state.presets);
    assert_eq!(persists(&without.effects), 0);

    // Nor does what a station happens to play.
    playback.metadata.station = Some("A".into());
    playback.metadata.art_url = Some("http://a/song.png".into());
    let song = reduce(without.state, Event::PlaybackObserved(playback), policy());
    assert_eq!(song.state.presets, learned.state.presets);
}

fn amplifier_standby_requested(result: &libretouch_ctrl_core::Reduction) -> bool {
    result
        .effects
        .iter()
        .any(|effect| matches!(effect, Effect::SetAmplifierStandby { standby: true, .. }))
}

#[test]
fn shutdown_suspends_batahola_before_the_amplifier() {
    let result = reduce(
        active(PlaybackStatus::Playing),
        Event::ShutdownRequested,
        policy(),
    );
    let operation = operation(&result.state);
    assert!(
        result
            .effects
            .contains(&Effect::Batahola(BataholaCommand::Suspend { operation }))
    );
    assert!(
        !amplifier_standby_requested(&result),
        "the amplifier must stay on while the fade is still audible"
    );

    // Batahola replies once the fade is done; shutting down, that reply is
    // enough, without waiting for its Suspended property.
    let result = reduce(
        result.state,
        Event::BataholaSuspended {
            operation,
            result: Ok(()),
        },
        policy(),
    );
    assert!(amplifier_standby_requested(&result));

    let result = reduce(
        result.state,
        Event::AmplifierSet {
            operation,
            standby: true,
            result: Ok(()),
        },
        policy(),
    );
    assert_eq!(result.state.operating_mode, OperatingMode::Standby);
}

#[test]
fn shutdown_puts_the_amplifier_into_standby_even_if_batahola_fails() {
    let result = reduce(
        active(PlaybackStatus::Playing),
        Event::ShutdownRequested,
        policy(),
    );
    let operation = operation(&result.state);

    let result = reduce(
        result.state,
        Event::BataholaSuspended {
            operation,
            result: Err(EffectError::unavailable("batahola is gone")),
        },
        policy(),
    );
    assert!(
        matches!(
            result.state.operating_mode,
            OperatingMode::EnteringStandby { .. }
        ),
        "a failed suspend must not send a stopping device back to active"
    );
    assert!(amplifier_standby_requested(&result));
}

#[test]
fn nothing_wakes_a_device_that_is_shutting_down() {
    let mut state = active(PlaybackStatus::Stopped);
    state.operating_mode = OperatingMode::Standby;
    let result = reduce(state, Event::ShutdownRequested, policy());
    assert_eq!(result.state.operating_mode, OperatingMode::Standby);
    assert!(result.effects.iter().all(|effect| !matches!(
        effect,
        Effect::Batahola(BataholaCommand::Suspend { .. }) | Effect::SetAmplifierStandby { .. }
    )));

    let result = command(
        result.state,
        Command::SetActive(true),
        CommandOrigin::Keypad,
    );
    assert_eq!(result.state.operating_mode, OperatingMode::Standby);
    let result = reduce(result.state, Event::SourceActivated, policy());
    assert_eq!(result.state.operating_mode, OperatingMode::Standby);
}

fn request(state: DeviceState, id: &str) -> libretouch_ctrl_core::Reduction {
    command(
        state,
        Command::RequestConfirmation {
            id: id.into(),
            name: "Phone".into(),
            code: libretouch_ctrl_core::PairingCode::new("123456".into()).unwrap(),
        },
        CommandOrigin::Bus,
    )
}

fn resolved(effects: &[Effect]) -> Option<(String, libretouch_ctrl_core::ConfirmationOutcome)> {
    effects.iter().find_map(|effect| match effect {
        Effect::ConfirmationResolved { id, outcome } => Some((id.clone(), *outcome)),
        _ => None,
    })
}

#[test]
fn the_source_key_confirms_a_pending_request_instead_of_switching_source() {
    let requested = request(active(PlaybackStatus::Playing), "e1");
    assert!(requested.state.confirmation.is_some());
    assert!(requested.effects.iter().any(|effect| matches!(
        effect,
        Effect::ArmConfirmationTimer { id, .. } if id == "e1"
    )));
    let answered = command(
        requested.state,
        Command::SelectSource("aux".into()),
        CommandOrigin::Keypad,
    );
    assert!(answered.state.confirmation.is_none());
    assert_eq!(
        resolved(&answered.effects),
        Some((
            "e1".into(),
            libretouch_ctrl_core::ConfirmationOutcome::Confirmed
        ))
    );
    assert!(
        !answered
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::Batahola(_)))
    );
}

#[test]
fn the_power_key_rejects_and_does_not_enter_standby() {
    let requested = request(active(PlaybackStatus::Playing), "e2");
    let answered = command(requested.state, Command::TogglePower, CommandOrigin::Keypad);
    assert_eq!(
        resolved(&answered.effects),
        Some((
            "e2".into(),
            libretouch_ctrl_core::ConfirmationOutcome::Rejected
        ))
    );
    assert_eq!(answered.state.operating_mode, OperatingMode::Active);
}

#[test]
fn volume_keeps_working_and_a_remote_cannot_confirm() {
    let requested = request(active(PlaybackStatus::Playing), "e3");
    let volume = command(
        requested.state,
        Command::AdjustVolume(libretouch_ctrl_core::VolumeDirection::Up),
        CommandOrigin::Keypad,
    );
    assert!(volume.state.confirmation.is_some());
    let remote = command(
        volume.state,
        Command::SelectSource("aux".into()),
        CommandOrigin::Ir,
    );
    assert!(remote.state.confirmation.is_some());
    assert!(resolved(&remote.effects).is_none());
}

#[test]
fn only_one_request_at_a_time_and_only_from_the_bus() {
    let first = request(active(PlaybackStatus::Playing), "a");
    let second = request(first.state.clone(), "b");
    assert_eq!(second.state.confirmation.unwrap().id, "a");
    let from_api = command(
        active(PlaybackStatus::Playing),
        Command::RequestConfirmation {
            id: "c".into(),
            name: "x".into(),
            code: libretouch_ctrl_core::PairingCode::new("000000".into()).unwrap(),
        },
        CommandOrigin::Api {
            client_id: "x".into(),
        },
    );
    assert!(from_api.state.confirmation.is_none());
}

#[test]
fn a_request_expires_only_for_its_own_id() {
    let requested = request(active(PlaybackStatus::Playing), "e4");
    let stale = reduce(
        requested.state,
        Event::ConfirmationExpired { id: "other".into() },
        policy(),
    );
    assert!(stale.state.confirmation.is_some());
    let expired = reduce(
        stale.state,
        Event::ConfirmationExpired { id: "e4".into() },
        policy(),
    );
    assert_eq!(
        resolved(&expired.effects),
        Some((
            "e4".into(),
            libretouch_ctrl_core::ConfirmationOutcome::Expired
        ))
    );
    let cancelled = command(
        request(active(PlaybackStatus::Paused), "e5").state,
        Command::CancelConfirmation { id: "e5".into() },
        CommandOrigin::Bus,
    );
    assert!(cancelled.state.confirmation.is_none());
    assert!(resolved(&cancelled.effects).is_none());
}

#[test]
fn a_device_name_is_trimmed_validated_persisted_and_applied() {
    let named = command(
        active(PlaybackStatus::Paused),
        Command::SetDeviceName("  Kitchen  ".into()),
        CommandOrigin::Bus,
    );
    assert_eq!(named.state.device_name.as_deref(), Some("Kitchen"));
    assert!(named.effects.iter().any(|effect| matches!(
        effect,
        Effect::Persist(p) if p.device_name.as_deref() == Some("Kitchen")
    )));
    assert!(
        named
            .effects
            .contains(&Effect::ApplyDeviceName("Kitchen".into()))
    );
    for bad in ["", "   ", "line\nbreak"] {
        let rejected = command(
            named.state.clone(),
            Command::SetDeviceName(bad.into()),
            CommandOrigin::Bus,
        );
        assert_eq!(
            rejected.state.device_name.as_deref(),
            Some("Kitchen"),
            "{bad:?}"
        );
    }
    let long = command(
        named.state,
        Command::SetDeviceName("x".repeat(65)),
        CommandOrigin::Bus,
    );
    assert_eq!(long.state.device_name.as_deref(), Some("Kitchen"));
}

fn method(state: &DeviceState) -> Option<WifiSetupMethod> {
    state.wifi_setup.as_ref().and_then(|setup| setup.method)
}

/// What the menu has selected.
fn selected(state: &DeviceState) -> Option<WifiSetupMethod> {
    match state.wifi_setup.as_ref()?.view {
        WifiSetupView::Menu { selected } => Some(selected),
        _ => None,
    }
}

#[test]
fn wifi_setup_is_chosen_from_a_menu_with_the_keys_of_the_device() {
    use WifiSetupMethod::{EasyConnect, Network};
    let begin = |state, origin| command(state, Command::BeginWifiSetup, origin);
    let press = |state, key| command(state, key, CommandOrigin::Keypad);
    let aux = || Command::SelectSource("aux".into());
    let idle = || active(PlaybackStatus::Stopped);
    assert!(begin(idle(), CommandOrigin::Bus).state.wifi_setup.is_none());
    assert!(begin(idle(), CommandOrigin::Ir).state.wifi_setup.is_none());
    let without_display = DeviceState {
        display: DisplayState::Unavailable,
        ..idle()
    };
    assert!(
        begin(without_display, CommandOrigin::Keypad)
            .state
            .wifi_setup
            .is_none()
    );

    let menu = begin(idle(), CommandOrigin::Keypad).state;
    assert_eq!((selected(&menu), method(&menu)), (Some(Network), None));
    let old = menu.wifi_setup.as_ref().unwrap().operation;

    // The volume keys select, and leave the volume alone.
    let quieter = press(menu, Command::AdjustVolume(VolumeDirection::Down));
    assert_eq!(selected(&quieter.state), Some(EasyConnect));
    let louder = press(quieter.state, Command::AdjustVolume(VolumeDirection::Up));
    assert_eq!(selected(&louder.state), Some(Network));
    let again = press(louder.state, Command::AdjustVolume(VolumeDirection::Down));
    let chosen = press(again.state, aux());
    assert_eq!(method(&chosen.state), Some(EasyConnect));
    assert!(
        ![
            &quieter.effects,
            &louder.effects,
            &again.effects,
            &chosen.effects
        ]
        .into_iter()
        .flatten()
        .any(|effect| matches!(effect, Effect::Batahola(_))),
        "neither the volume nor the source changes"
    );

    // The end of the menu's own session changes nothing any more.
    let late = Event::WifiSetupClosed { operation: old };
    let state = reduce(chosen.state, late, policy()).state;
    // Nor does the source key, once a way is chosen.
    let state = press(state, aux()).state;
    assert_eq!(method(&state), Some(EasyConnect));

    // The power key leads back to the menu, and then out of it.
    let back = press(state, Command::TogglePower).state;
    assert_eq!((selected(&back), method(&back)), (Some(EasyConnect), None));
    let ended = press(back, Command::TogglePower);
    assert!(ended.state.wifi_setup.is_none());
    assert_eq!(ended.state.operating_mode, OperatingMode::Active);
    assert!(
        ended
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::StopWifiSetup { .. }))
    );
}

#[test]
fn the_power_key_closes_a_finished_wifi_setup() {
    let state = command(
        active(PlaybackStatus::Stopped),
        Command::BeginWifiSetup,
        CommandOrigin::Keypad,
    )
    .state;
    let aux = Command::SelectSource("aux".into());
    let state = command(state, aux, CommandOrigin::Keypad).state;
    let connected = Event::WifiSetupChanged {
        operation: state.wifi_setup.as_ref().unwrap().operation,
        view: WifiSetupView::Connected {
            ssid: "Home".into(),
        },
    };
    let state = reduce(state, connected, policy()).state;
    let state = command(state, Command::TogglePower, CommandOrigin::Keypad).state;
    assert!(state.wifi_setup.is_none());
}

#[test]
fn a_client_can_be_confirmed_while_wifi_is_set_up() {
    let mut state = command(
        active(PlaybackStatus::Stopped),
        Command::BeginWifiSetup,
        CommandOrigin::Keypad,
    )
    .state;
    let request = Command::RequestConfirmation {
        id: "a".into(),
        name: "Phone".into(),
        code: libretouch_ctrl_core::PairingCode::new("123456".into()).unwrap(),
    };
    state = command(state, request, CommandOrigin::Bus).state;
    let aux = Command::SelectSource("aux".into());
    let answered = command(state, aux, CommandOrigin::Keypad);
    assert!(answered.state.confirmation.is_none());
    assert_eq!(
        selected(&answered.state),
        Some(WifiSetupMethod::Network),
        "Aux answered the question instead of choosing"
    );
}

#[test]
fn the_join_code_stays_out_of_the_log() {
    let view = WifiSetupView::JoinNetwork {
        code: "WIFI:T:WPA;S:x;P:secret;;".into(),
    };
    assert!(!format!("{view:?}").contains("secret"));
}

#[test]
fn the_night_sets_the_maximum_volume_whenever_batahola_needs_to_know() {
    let maxima = |reduction: &libretouch_ctrl_core::Reduction| {
        reduction
            .effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Batahola(BataholaCommand::SetMaxVolume(max)) => Some(*max),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let night = libretouch_ctrl_core::NightMode {
        enabled: true,
        volume: 60,
        ..Default::default()
    };
    let set = command(
        active(PlaybackStatus::Playing),
        Command::SetNightMode(night.clone()),
        CommandOrigin::Bus,
    );
    assert!(maxima(&set).is_empty(), "the time is not known yet");
    assert!(
        set.effects
            .iter()
            .any(|effect| matches!(effect, Effect::Persist(p) if p.night == night))
    );

    let half = reduce(set.state, Event::NightLevel(50), policy());
    assert_eq!(maxima(&half), [0.8]);
    assert!(half.effects.contains(&Effect::Render));

    let playback = half.state.playback.clone();
    let gone = PlaybackMirror {
        connected: false,
        ..playback.clone()
    };
    let gone = reduce(half.state, Event::PlaybackObserved(gone), policy());
    assert!(maxima(&gone).is_empty());
    let later = reduce(gone.state, Event::NightLevel(100), policy());
    assert!(maxima(&later).is_empty());
    let back = reduce(later.state, Event::PlaybackObserved(playback), policy());
    assert_eq!(maxima(&back), [0.6]);

    let bad = libretouch_ctrl_core::NightMode {
        volume: 0,
        ..night.clone()
    };
    let bad = command(back.state, Command::SetNightMode(bad), CommandOrigin::Bus);
    assert_eq!(bad.state.night, night);
}

#[test]
fn standby_disconnects_the_phones_that_are_not_to_stay() {
    let phone = |address: &str, connected| BluetoothDevice {
        address: address.into(),
        name: "Phone".into(),
        connected,
    };
    let mut state = active(PlaybackStatus::Playing);
    state.bluetooth_devices = vec![phone("A", true), phone("B", true), phone("C", false)];
    let stays = |address: &str, stays| Command::SetBluetoothStays {
        address: address.into(),
        stays,
    };

    let unknown = command(state.clone(), stays("D", true), CommandOrigin::Bus);
    assert!(unknown.state.bluetooth_stays.is_empty());
    let result = command(state, stays("B", true), CommandOrigin::Bus);
    assert!(
        result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::Persist(p) if p.bluetooth_stays.contains("B")))
    );

    let result = command(result.state, Command::SetActive(false), CommandOrigin::Bus);
    let operation = operation(&result.state);
    let disconnects = |effects: &[Effect]| {
        effects.iter().find_map(|effect| match effect {
            Effect::DisconnectBluetooth(addresses) => Some(addresses.clone()),
            _ => None,
        })
    };
    assert_eq!(disconnects(&result.effects), None, "still fading out");
    let mut state = result.state;
    state.pending_amplifier = Some((operation, true));
    let result = reduce(
        state,
        Event::AmplifierSet {
            operation,
            standby: true,
            result: Ok(()),
        },
        policy(),
    );
    assert_eq!(result.state.operating_mode, OperatingMode::Standby);
    assert_eq!(disconnects(&result.effects), Some(vec!["A".to_owned()]));

    // One that connects in standby is not sent away again.
    let result = reduce(
        result.state,
        Event::BluetoothDevices(vec![phone("A", true)]),
        policy(),
    );
    assert_eq!(disconnects(&result.effects), None);

    let result = command(result.state, stays("A", true), CommandOrigin::Bus);
    let result = command(result.state, stays("A", false), CommandOrigin::Bus);
    assert!(result.state.bluetooth_stays.is_empty());
}
