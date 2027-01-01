use std::time::Duration;

use crate::{
    AdapterStatus, AmplifierState, BataholaCommand, BluetoothPairingSession, Command,
    CommandOrigin, ConfirmationOutcome, ConfirmationSession, DegradedReason, DeviceState, Effect,
    Event, OperatingMode, OperationId, PlaybackStatus, Subsystem, VolumeDirection, WakeCause,
    WifiSetupMethod, WifiSetupSession, WifiSetupView,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Policy {
    pub idle_timeout: Duration,
    pub volume_step: f64,
    pub bluetooth_pairing_window: Duration,
    pub confirmation_window: Duration,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            idle_timeout: Duration::from_mins(15),
            volume_step: 0.05,
            bluetooth_pairing_window: Duration::from_mins(1),
            confirmation_window: Duration::from_mins(1),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reduction {
    pub state: DeviceState,
    pub effects: Vec<Effect>,
}

#[must_use]
#[allow(clippy::too_many_lines)] // The top-level match makes the complete event policy auditable.
pub fn reduce(mut state: DeviceState, event: Event, policy: Policy) -> Reduction {
    let before = state.clone();
    let mut effects = Vec::new();
    match event {
        Event::Command { command, origin } => {
            handle_command(&mut state, command, &origin, policy, &mut effects);
        }
        Event::PersistentLoaded(persistent) => {
            state.presets = persistent.presets;
            state.device_name = persistent.device_name;
            state.standby_after = persistent
                .standby_after
                .filter(|seconds| crate::is_valid_standby_after(*seconds));
            if persistent.night.is_valid() {
                state.night = persistent.night;
            }
            state.bluetooth_stays = persistent.bluetooth_stays;
            restart_idle(&mut state, &mut effects);
            if let Some(name) = &state.device_name {
                effects.push(Effect::ApplyDeviceName(name.clone()));
            }
        }
        Event::NightLevel(level) => {
            state.night_level = Some(level.min(100));
        }
        Event::ConfirmationExpired { id } => {
            resolve_confirmation(&mut state, &id, ConfirmationOutcome::Expired, &mut effects);
        }
        Event::BluetoothPairingOpened { operation, passkey } => {
            state.bluetooth_pairing = Some(BluetoothPairingSession { operation, passkey });
            cancel_idle(&mut state, &mut effects);
        }
        Event::BluetoothPairingClosed { operation } => {
            if state
                .bluetooth_pairing
                .as_ref()
                .is_some_and(|session| session.operation == operation)
            {
                state.bluetooth_pairing = None;
            }
        }
        Event::BluetoothPairingWindowClosed { operation } => {
            if state.bluetooth_pairing_window == Some(operation) {
                state.bluetooth_pairing_window = None;
                state.bluetooth_pairing = None;
            }
        }
        Event::BluetoothDevices(devices) => {
            state.bluetooth_devices = devices;
        }
        Event::WifiSetupChanged { operation, view } => {
            if let Some(session) = &mut state.wifi_setup
                && session.operation == operation
            {
                session.view = view;
            }
        }
        Event::WifiSetupClosed { operation } => {
            if state
                .wifi_setup
                .as_ref()
                .is_some_and(|session| session.operation == operation)
            {
                state.wifi_setup = None;
            }
        }
        Event::PlaybackObserved(mut playback) => {
            playback.normalize();
            if let Some((source, desired)) = &state.pending_volume {
                if playback.connected && playback.active_source.as_ref() == source.as_ref() {
                    // BlueZ quantizes AVRCP absolute volume to 0..=127. Keep
                    // the newest local target while older writes are still
                    // reflected through Batahola, then release it when the
                    // quantized acknowledgement reaches that target.
                    if (playback.volume - desired).abs() <= 1.0 / 127.0 {
                        state.pending_volume = None;
                    } else {
                        playback.volume = state.playback.volume;
                    }
                } else {
                    state.pending_volume = None;
                }
            }
            state.playback = playback;
            learn_artwork(&mut state, &mut effects);

            if matches!(state.operating_mode, OperatingMode::Starting)
                && state.playback.connected
                && !state.playback.suspended
                && matches!(
                    state.playback.status,
                    PlaybackStatus::Stopped | PlaybackStatus::Paused
                )
            {
                // A device that was switched on at the mains waits in standby.
                // One that plays already, because only this daemon restarted
                // or a phone was quicker, is left alone.
                begin_standby(&mut state, &mut effects);
            } else if matches!(state.operating_mode, OperatingMode::Starting)
                && state.playback.connected
            {
                let operation = state.allocate_operation();
                // Released already: only the amplifier is left to do.
                let standby = state.playback.suspended;
                state.operating_mode = if standby {
                    OperatingMode::EnteringStandby { operation }
                } else {
                    OperatingMode::Active
                };
                state.pending_amplifier = Some((operation, standby));
                effects.push(Effect::SetAmplifierStandby { operation, standby });
            } else {
                reconcile_transition(&mut state, &mut effects);
            }
        }
        Event::SourceActivated => {
            if matches!(state.operating_mode, OperatingMode::Standby) {
                begin_wake(&mut state, WakeCause::Source, &mut effects);
            }
        }
        Event::Activity => restart_idle(&mut state, &mut effects),
        Event::IdleExpired { generation } => {
            if state.idle_armed && state.idle_generation == generation && is_idle(&state) {
                begin_standby(&mut state, &mut effects);
            }
        }
        Event::AdapterStatus { subsystem, status } => {
            let unavailable = matches!(status, AdapterStatus::Unavailable(_));
            match status {
                AdapterStatus::Available => {
                    state.degraded.remove(&subsystem);
                }
                AdapterStatus::Unavailable(error) => {
                    let reason = DegradedReason {
                        code: error.code,
                        detail: error.detail,
                    };
                    state.degraded.insert(subsystem, reason);
                }
            }
            if subsystem == Subsystem::Amplifier && unavailable {
                state.amplifier_output_state = AmplifierState::Unavailable;
                refresh_amplifier_state(&mut state);
            }
        }
        Event::BataholaSuspended { operation, result } => {
            if matches!(state.operating_mode, OperatingMode::EnteringStandby { operation: current } if current == operation)
            {
                match result {
                    // Shutting down, the reply alone is enough: Batahola only
                    // replies once the fade is done, and waiting for its
                    // Suspended property as well would only risk missing it
                    // while the bus connection is going away.
                    Ok(()) if state.shutting_down => {
                        state.suspend_command_complete = Some(operation);
                        request_amplifier_standby(&mut state, operation, &mut effects);
                    }
                    Ok(()) => {
                        state.suspend_command_complete = Some(operation);
                        reconcile_transition(&mut state, &mut effects);
                    }
                    // Batahola unreachable or failing: the amplifier still
                    // has to go to standby before the daemon exits.
                    Err(error) if state.shutting_down => {
                        set_degraded(&mut state, Subsystem::Batahola, error.code, error.detail);
                        request_amplifier_standby(&mut state, operation, &mut effects);
                    }
                    Err(error) => {
                        state.operating_mode = OperatingMode::Active;
                        set_degraded(&mut state, Subsystem::Batahola, error.code, error.detail);
                    }
                }
            }
        }
        Event::ShutdownRequested => {
            state.shutting_down = true;
            match state.operating_mode {
                OperatingMode::Starting
                | OperatingMode::Active
                | OperatingMode::LeavingStandby { .. } => begin_standby(&mut state, &mut effects),
                OperatingMode::EnteringStandby { .. } | OperatingMode::Standby => {}
            }
        }
        Event::BataholaResumed { operation, result } => {
            if matches!(state.operating_mode, OperatingMode::LeavingStandby { operation: current, .. } if current == operation)
            {
                match result {
                    Ok(()) => {
                        state.resume_command_complete = Some(operation);
                        reconcile_transition(&mut state, &mut effects);
                    }
                    Err(error) => {
                        state.operating_mode = OperatingMode::Standby;
                        set_degraded(&mut state, Subsystem::Batahola, error.code, error.detail);
                        state.pending_amplifier = Some((operation, true));
                        effects.push(Effect::SetAmplifierStandby {
                            operation,
                            standby: true,
                        });
                    }
                }
            }
        }
        Event::AmplifierSet {
            operation,
            standby,
            result,
        } => {
            if state.pending_amplifier != Some((operation, standby)) {
                return Reduction { state, effects };
            }
            state.pending_amplifier = None;
            match result {
                Ok(()) => {
                    state.degraded.remove(&Subsystem::Amplifier);
                    state.amplifier_output_state = if standby {
                        AmplifierState::Standby
                    } else {
                        AmplifierState::Active
                    };
                    refresh_amplifier_state(&mut state);
                    match state.operating_mode.clone() {
                        OperatingMode::EnteringStandby { operation: current }
                            if current == operation =>
                        {
                            state.operating_mode = OperatingMode::Standby;
                        }
                        OperatingMode::LeavingStandby {
                            operation: current,
                            cause,
                        } if current == operation => {
                            if cause == WakeCause::Source {
                                // The source is already playing — the amplifier
                                // was the only thing standing between it and
                                // being audible. Waiting on Batahola's
                                // suspended flag here would hang the wake on a
                                // report the daemon has already superseded by
                                // granting the activation.
                                state.operating_mode = OperatingMode::Active;
                                state.display = crate::DisplayState::Visible;
                            } else {
                                effects
                                    .push(Effect::Batahola(BataholaCommand::Resume { operation }));
                            }
                        }
                        _ => {}
                    }
                }
                Err(error) => {
                    state.amplifier_output_state = AmplifierState::Unavailable;
                    refresh_amplifier_state(&mut state);
                    set_degraded(&mut state, Subsystem::Amplifier, error.code, error.detail);
                    match state.operating_mode {
                        OperatingMode::EnteringStandby { operation: current }
                            if current == operation =>
                        {
                            state.operating_mode = OperatingMode::Standby;
                        }
                        OperatingMode::LeavingStandby {
                            operation: current, ..
                        } if current == operation => {
                            state.operating_mode = OperatingMode::Standby;
                        }
                        _ => {}
                    }
                }
            }
        }
        Event::AmplifierFaultObserved(fault) => {
            state.amplifier_fault_asserted = fault;
            refresh_amplifier_state(&mut state);
        }
        Event::DisplayPresented {
            revision,
            blank,
            result,
        } => {
            // A completion for an older view must not describe the current display.
            if revision != state.revision {
                return Reduction { state, effects };
            }
            match result {
                Ok(()) => {
                    state.display = if blank {
                        crate::DisplayState::Blank
                    } else {
                        crate::DisplayState::Visible
                    };
                    state.degraded.remove(&Subsystem::Display);
                }
                Err(error) => {
                    state.display = crate::DisplayState::Unavailable;
                    set_degraded(&mut state, Subsystem::Display, error.code, error.detail);
                }
            }
        }
    }
    if matches!(state.operating_mode, OperatingMode::Standby)
        && let Some(cause) = state.wake_when_standby.take()
    {
        begin_wake(&mut state, cause, &mut effects);
    }
    reconcile_idle(&mut state, policy, &mut effects);
    follow_night(&before, &state, &mut effects);
    leave_phones(&before, &state, &mut effects);
    if !externally_equal(&before, &state) {
        state.revision = before.revision.wrapping_add(1);
        if !effects.contains(&Effect::Render) {
            effects.push(Effect::Render);
        }
    }
    Reduction { state, effects }
}

#[allow(clippy::too_many_lines)] // One arm per command keeps the command policy auditable.
fn handle_command(
    state: &mut DeviceState,
    command: Command,
    origin: &CommandOrigin,
    policy: Policy,
    effects: &mut Vec<Effect>,
) {
    if answer_confirmation_for_physical_command(state, &command, origin, effects) {
        return;
    }

    if dismiss_bluetooth_pairing_for_physical_command(state, &command, origin, effects) {
        return;
    }

    if steer_wifi_setup_for_physical_command(state, &command, origin, effects) {
        return;
    }

    match command {
        Command::SetActive(active) => set_active(state, active, wake_cause(origin), effects),
        Command::TogglePower => {
            let active = match state.operating_mode {
                OperatingMode::Active => false,
                OperatingMode::EnteringStandby { .. } => state.wake_when_standby.is_none(),
                _ => true,
            };
            set_active(state, active, wake_cause(origin), effects);
        }
        Command::PlayPause => effects.push(Effect::Batahola(
            if matches!(
                state.playback.status,
                PlaybackStatus::Playing | PlaybackStatus::Buffering
            ) {
                BataholaCommand::Pause
            } else {
                BataholaCommand::Play
            },
        )),
        Command::Play => effects.push(Effect::Batahola(BataholaCommand::Play)),
        Command::Pause => effects.push(Effect::Batahola(BataholaCommand::Pause)),
        Command::Next => effects.push(Effect::Batahola(BataholaCommand::Next)),
        Command::Previous => effects.push(Effect::Batahola(BataholaCommand::Previous)),
        Command::SetVolume(volume) => {
            if volume.is_finite() {
                let volume = volume.clamp(0.0, 1.0);
                state.playback.volume = volume;
                state.pending_volume = Some((state.playback.active_source.clone(), volume));
                effects.push(Effect::Batahola(BataholaCommand::SetVolume(volume)));
            }
        }
        Command::AdjustVolume(direction) => {
            let volume = next_volume(state.playback.volume, direction, policy.volume_step);
            state.playback.volume = volume;
            state.pending_volume = Some((state.playback.active_source.clone(), volume));
            effects.push(Effect::Batahola(BataholaCommand::SetVolume(volume)));
        }
        Command::SetMuted(muted) => {
            effects.push(Effect::Batahola(BataholaCommand::SetMuted(muted)));
        }
        Command::SelectSource(source) if !source.trim().is_empty() => {
            effects.push(Effect::Batahola(BataholaCommand::SelectSource(source)));
        }
        Command::SelectPreset(slot) => {
            if let Some(preset) = state.presets[usize::from(slot.get() - 1)].as_ref() {
                effects.push(Effect::Batahola(BataholaCommand::ActivateSourceItem {
                    source_id: preset.source_id.clone(),
                    item_id: preset.item_id.clone(),
                }));
            }
        }
        Command::AssignPreset { slot, preset } => {
            if preset.is_valid() {
                state.presets[usize::from(slot.get() - 1)] = Some(preset);
                effects.push(persist(state));
            }
        }
        Command::ClearPreset(slot) => {
            state.presets[usize::from(slot.get() - 1)] = None;
            effects.push(persist(state));
        }
        Command::SwapPresets(one, other) => {
            if one != other {
                state
                    .presets
                    .swap(usize::from(one.get() - 1), usize::from(other.get() - 1));
                effects.push(persist(state));
            }
        }
        Command::BeginBluetoothPairing => {
            begin_bluetooth_pairing(state, origin, policy, effects);
        }
        Command::BeginWifiSetup => {
            // Only someone at the device may open it to a new network, and
            // without a display there is no code to scan.
            if matches!(origin, CommandOrigin::Keypad)
                && matches!(
                    state.display,
                    crate::DisplayState::Visible | crate::DisplayState::Blank
                )
            {
                close_bluetooth_pairing(state, effects);
                // The way that works with every phone comes first.
                open_wifi_menu(state, WifiSetupMethod::Network, effects);
            }
        }
        command @ (Command::RequestConfirmation { .. }
        | Command::CancelConfirmation { .. }
        | Command::SetDeviceName(_)
        | Command::SetStandbyAfter(_)
        | Command::SetNightMode(_)
        | Command::SetBluetoothStays { .. }) => {
            handle_bus_command(state, command, origin, policy, effects);
        }
        // Nothing modal to cancel; an empty source names nothing.
        Command::CancelForeground | Command::SelectSource(_) => {}
    }
}

/// Commands only local clients send: confirmations and settings.
fn handle_bus_command(
    state: &mut DeviceState,
    command: Command,
    origin: &CommandOrigin,
    policy: Policy,
    effects: &mut Vec<Effect>,
) {
    match command {
        Command::RequestConfirmation { id, name, code } => {
            if state.confirmation.is_some()
                || !matches!(origin, CommandOrigin::Bus)
                || id.is_empty()
                || id.len() > crate::MAX_LABEL_BYTES
                || name.trim().is_empty()
                || name.len() > crate::MAX_LABEL_BYTES
            {
                return;
            }
            state.confirmation = Some(ConfirmationSession {
                id: id.clone(),
                name,
                code,
            });
            cancel_idle(state, effects);
            effects.push(Effect::ArmConfirmationTimer {
                id,
                deadline: policy.confirmation_window,
            });
        }
        Command::CancelConfirmation { id } => {
            if state.confirmation.as_ref().is_some_and(|c| c.id == id) {
                state.confirmation = None;
            }
        }
        Command::SetDeviceName(name) => {
            let name = name.trim().to_owned();
            if !name.is_empty()
                && name.len() <= crate::MAX_DEVICE_NAME_BYTES
                && !name.chars().any(char::is_control)
                && state.device_name.as_deref() != Some(name.as_str())
            {
                state.device_name = Some(name.clone());
                effects.push(persist(state));
                effects.push(Effect::ApplyDeviceName(name));
            }
        }
        Command::SetStandbyAfter(seconds)
            if crate::is_valid_standby_after(seconds) && state.standby_after != Some(seconds) =>
        {
            state.standby_after = Some(seconds);
            effects.push(persist(state));
            restart_idle(state, effects);
        }
        Command::SetNightMode(night) if night.is_valid() && state.night != night => {
            state.night = night;
            effects.push(persist(state));
        }
        Command::SetBluetoothStays { address, stays }
            if state.bluetooth_stays.contains(&address) != stays
                && state.bluetooth_devices.iter().any(|d| d.address == address) =>
        {
            // Devices that are no longer paired go with this.
            state.bluetooth_stays = state
                .bluetooth_devices
                .iter()
                .map(|device| &device.address)
                .filter(|known| {
                    if **known == address {
                        stays
                    } else {
                        state.bluetooth_stays.contains(*known)
                    }
                })
                .cloned()
                .collect();
            effects.push(persist(state));
        }
        _ => {}
    }
}

/// The next multiple of `step` above or below `volume`, so that a volume set
/// elsewhere to a value in between comes back onto the steps.
///
/// Players round the volume to their own scale and report 0.299 for 0.3. What
/// shows as a multiple in whole percent therefore counts as one.
fn next_volume(volume: f64, direction: VolumeDirection, step: f64) -> f64 {
    let steps = volume / step;
    let tolerance = (0.005 / step).min(0.5);
    let target = match direction {
        VolumeDirection::Up => (steps + tolerance).floor() + 1.0,
        VolumeDirection::Down => (steps - tolerance).ceil() - 1.0,
    };
    // Without the rounding, 7 × 0.1 is slightly more than 0.7.
    ((target * step * 1e6).round() / 1e6).clamp(0.0, 1.0)
}

/// Keep the picture of what is playing with the presets that stand for it.
/// Not every client sends one along when it saves a preset, and it can move.
fn learn_artwork(state: &mut DeviceState, effects: &mut Vec<Effect>) {
    let playing = &state.playback;
    if playing.metadata.station.is_some() {
        // The cover of one song, not of the station that the preset is.
        return;
    }
    let (Some(source), Some(item), Some(artwork)) = (
        &playing.active_source,
        &playing.metadata.track_id,
        &playing.metadata.art_url,
    ) else {
        return;
    };
    if artwork.is_empty() || artwork.len() > crate::state::MAX_ADDRESS_BYTES {
        return;
    }
    let mut changed = false;
    for preset in state.presets.iter_mut().flatten() {
        if preset.source_id == *source
            && preset.item_id == *item
            && preset.artwork.as_ref() != Some(artwork)
        {
            preset.artwork = Some(artwork.clone());
            changed = true;
        }
    }
    if changed {
        effects.push(persist(state));
    }
}

fn persist(state: &DeviceState) -> Effect {
    Effect::Persist(crate::PersistentState {
        presets: state.presets.clone(),
        device_name: state.device_name.clone(),
        standby_after: state.standby_after,
        night: state.night.clone(),
        bluetooth_stays: state.bluetooth_stays.clone(),
    })
}

/// While a confirmation is pending, a short press of the source key on the
/// device confirms it and the power key rejects it; neither does its usual
/// action then. Every other key keeps working.
fn answer_confirmation_for_physical_command(
    state: &mut DeviceState,
    command: &Command,
    origin: &CommandOrigin,
    effects: &mut Vec<Effect>,
) -> bool {
    let Some(id) = state.confirmation.as_ref().map(|c| c.id.clone()) else {
        return false;
    };
    let outcome = match (command, origin) {
        (Command::SelectSource(_), CommandOrigin::Keypad) => ConfirmationOutcome::Confirmed,
        (Command::TogglePower, CommandOrigin::Keypad | CommandOrigin::Ir) => {
            ConfirmationOutcome::Rejected
        }
        _ => return false,
    };
    resolve_confirmation(state, &id, outcome, effects);
    true
}

fn resolve_confirmation(
    state: &mut DeviceState,
    id: &str,
    outcome: ConfirmationOutcome,
    effects: &mut Vec<Effect>,
) {
    if state.confirmation.as_ref().is_none_or(|c| c.id != id) {
        return;
    }
    state.confirmation = None;
    effects.push(Effect::ConfirmationResolved {
        id: id.to_owned(),
        outcome,
    });
}

fn dismiss_bluetooth_pairing_for_physical_command(
    state: &mut DeviceState,
    command: &Command,
    origin: &CommandOrigin,
    effects: &mut Vec<Effect>,
) -> bool {
    if !matches!(origin, CommandOrigin::Keypad | CommandOrigin::Ir)
        || matches!(command, Command::BeginBluetoothPairing)
        || (state.bluetooth_pairing_window.is_none() && state.bluetooth_pairing.is_none())
    {
        return false;
    }

    close_bluetooth_pairing(state, effects);
    if matches!(command, Command::TogglePower) {
        return false;
    }
    true
}

/// In the Wi-Fi menu the volume keys select, the source key confirms and the
/// power key leaves. Once a way is chosen, the power key leads back to the
/// menu, and the source key does nothing. Every other key keeps working.
fn steer_wifi_setup_for_physical_command(
    state: &mut DeviceState,
    command: &Command,
    origin: &CommandOrigin,
    effects: &mut Vec<Effect>,
) -> bool {
    if !matches!(origin, CommandOrigin::Keypad | CommandOrigin::Ir) {
        return false;
    }
    let Some(session) = &mut state.wifi_setup else {
        return false;
    };
    let keypad = matches!(origin, CommandOrigin::Keypad);
    match (command, &mut session.view) {
        (Command::AdjustVolume(direction), WifiSetupView::Menu { selected }) if keypad => {
            *selected = match direction {
                VolumeDirection::Up => WifiSetupMethod::Network,
                VolumeDirection::Down => WifiSetupMethod::EasyConnect,
            };
            true
        }
        (Command::SelectSource(_), view) if keypad => {
            if let WifiSetupView::Menu { selected } = view {
                let method = *selected;
                start_wifi_setup(state, Some(method), WifiSetupView::Starting, effects);
            }
            true
        }
        (Command::TogglePower | Command::CancelForeground, view) => {
            let done = matches!(
                view,
                WifiSetupView::Connecting | WifiSetupView::Connected { .. }
            );
            match session.method {
                Some(method) if !done => open_wifi_menu(state, method, effects),
                _ => stop_wifi_setup(state, effects),
            }
            true
        }
        (Command::BeginBluetoothPairing, _) => {
            stop_wifi_setup(state, effects);
            false
        }
        _ => false,
    }
}

fn open_wifi_menu(state: &mut DeviceState, selected: WifiSetupMethod, effects: &mut Vec<Effect>) {
    start_wifi_setup(state, None, WifiSetupView::Menu { selected }, effects);
}

fn start_wifi_setup(
    state: &mut DeviceState,
    method: Option<WifiSetupMethod>,
    view: WifiSetupView,
    effects: &mut Vec<Effect>,
) {
    let operation = state.allocate_operation();
    state.wifi_setup = Some(WifiSetupSession {
        operation,
        method,
        view,
    });
    cancel_idle(state, effects);
    effects.push(Effect::StartWifiSetup { operation, method });
}

fn stop_wifi_setup(state: &mut DeviceState, effects: &mut Vec<Effect>) {
    if let Some(session) = state.wifi_setup.take() {
        effects.push(Effect::StopWifiSetup {
            operation: session.operation,
        });
    }
}

fn begin_bluetooth_pairing(
    state: &mut DeviceState,
    origin: &CommandOrigin,
    policy: Policy,
    effects: &mut Vec<Effect>,
) {
    if !matches!(
        origin,
        CommandOrigin::Keypad | CommandOrigin::Api { .. } | CommandOrigin::Bus
    ) {
        return;
    }
    close_bluetooth_pairing(state, effects);
    let operation = state.allocate_operation();
    state.bluetooth_pairing_window = Some(operation);
    cancel_idle(state, effects);
    effects.push(Effect::OpenBluetoothPairing {
        operation,
        duration: policy.bluetooth_pairing_window,
    });
}

fn close_bluetooth_pairing(state: &mut DeviceState, effects: &mut Vec<Effect>) -> bool {
    let had_pairing = state.bluetooth_pairing.take().is_some();
    let Some(operation) = state.bluetooth_pairing_window.take() else {
        return had_pairing;
    };
    effects.push(Effect::CloseBluetoothPairing { operation });
    true
}

fn wake_cause(origin: &CommandOrigin) -> WakeCause {
    match origin {
        CommandOrigin::Api { .. } | CommandOrigin::Bus => WakeCause::Api,
        CommandOrigin::Keypad | CommandOrigin::Ir => WakeCause::PowerButton,
    }
}

fn set_active(state: &mut DeviceState, active: bool, cause: WakeCause, effects: &mut Vec<Effect>) {
    if matches!(state.operating_mode, OperatingMode::EnteringStandby { .. }) {
        // Not cut short: it fades the source out. A device that has just
        // started goes through it, too, and must not miss the first press.
        state.wake_when_standby = active.then_some(cause);
    } else if active && matches!(state.operating_mode, OperatingMode::Standby) {
        begin_wake(state, cause, effects);
    } else if !active && matches!(state.operating_mode, OperatingMode::Active) {
        begin_standby(state, effects);
    }
}

fn begin_standby(state: &mut DeviceState, effects: &mut Vec<Effect>) {
    let operation = state.allocate_operation();
    state.operating_mode = OperatingMode::EnteringStandby { operation };
    state.suspend_command_complete = None;
    state.wake_when_standby = None;
    cancel_idle(state, effects);
    // No separate Pause: Batahola's Suspend fades the source out, pauses it
    // once silent, and replies when done (protocol 1.4). A Pause sent first
    // would stop the audio abruptly, with the amplifier still on.
    effects.push(Effect::Batahola(BataholaCommand::Suspend { operation }));
}

/// Put the amplifier into standby as the last step of entering standby.
fn request_amplifier_standby(
    state: &mut DeviceState,
    operation: OperationId,
    effects: &mut Vec<Effect>,
) {
    if state.pending_amplifier != Some((operation, true)) {
        state.pending_amplifier = Some((operation, true));
        effects.push(Effect::SetAmplifierStandby {
            operation,
            standby: true,
        });
    }
}

fn begin_wake(state: &mut DeviceState, cause: WakeCause, effects: &mut Vec<Effect>) {
    if state.shutting_down {
        return;
    }
    let operation = state.allocate_operation();
    state.operating_mode = OperatingMode::LeavingStandby { operation, cause };
    state.resume_command_complete = None;
    state.pending_amplifier = Some((operation, false));
    effects.push(Effect::SetAmplifierStandby {
        operation,
        standby: false,
    });
}

fn reconcile_transition(state: &mut DeviceState, effects: &mut Vec<Effect>) {
    match state.operating_mode.clone() {
        OperatingMode::EnteringStandby { operation }
            if state.suspend_command_complete == Some(operation) && state.playback.suspended =>
        {
            request_amplifier_standby(state, operation, effects);
        }
        // A wake by a source finishes on the amplifier alone, in the
        // AmplifierSet arm: the source has the path already, so there is no
        // Resume to wait for. Every other wake asked Batahola to re-acquire
        // the path and is not done until it says it has.
        OperatingMode::LeavingStandby { operation, cause }
            if cause != WakeCause::Source
                && !state.playback.suspended
                && state.resume_command_complete == Some(operation) =>
        {
            state.operating_mode = OperatingMode::Active;
            state.display = crate::DisplayState::Visible;
        }
        _ => {}
    }
}

fn is_idle(state: &DeviceState) -> bool {
    matches!(state.operating_mode, OperatingMode::Active)
        && matches!(
            state.playback.status,
            PlaybackStatus::Stopped | PlaybackStatus::Paused
        )
        && state.confirmation.is_none()
        && state.bluetooth_pairing.is_none()
        && state.bluetooth_pairing_window.is_none()
        && state.wifi_setup.is_none()
}

/// Arm or cancel the idle timer to match the state. Runs after every event, so
/// that no way of becoming idle is missed.
fn reconcile_idle(state: &mut DeviceState, policy: Policy, effects: &mut Vec<Effect>) {
    let timeout = state.standby_after.map_or(policy.idle_timeout, |seconds| {
        Duration::from_secs(seconds.into())
    });
    let wanted = is_idle(state) && !timeout.is_zero();
    if wanted && !state.idle_armed {
        arm_idle(state, timeout, effects);
    } else if !wanted && state.idle_armed {
        cancel_idle(state, effects);
    }
}

/// Start the time without playback again, if it is running.
fn restart_idle(state: &mut DeviceState, effects: &mut Vec<Effect>) {
    if state.idle_armed {
        cancel_idle(state, effects);
    }
}

fn arm_idle(state: &mut DeviceState, deadline: Duration, effects: &mut Vec<Effect>) {
    state.idle_generation = state.idle_generation.wrapping_add(1);
    state.idle_armed = true;
    effects.push(Effect::ArmIdleTimer {
        generation: state.idle_generation,
        deadline,
    });
}

/// Tell Batahola what full volume stands for when that changes, and whenever
/// Batahola appears, because it does not keep it.
fn follow_night(before: &DeviceState, state: &DeviceState, effects: &mut Vec<Effect>) {
    let max_volume = |state: &DeviceState| {
        state
            .night_level
            .filter(|_| state.playback.connected)
            .map(|level| state.night.max_volume_at(level))
    };
    if let Some(now) = max_volume(state)
        && max_volume(before) != Some(now)
    {
        effects.push(Effect::Batahola(BataholaCommand::SetMaxVolume(now)));
    }
}

/// Disconnect the phones once the device is in standby, or any sound of a
/// phone, such as a notification, would wake it again. Not earlier: until the
/// fade is over they still play. Those that someone wants to wake the device
/// with stay.
fn leave_phones(before: &DeviceState, state: &DeviceState, effects: &mut Vec<Effect>) {
    if before.operating_mode == OperatingMode::Standby
        || state.operating_mode != OperatingMode::Standby
        || state.shutting_down
    {
        return;
    }
    let leaving: Vec<String> = state
        .bluetooth_devices
        .iter()
        .filter(|device| device.connected && !state.bluetooth_stays.contains(&device.address))
        .map(|device| device.address.clone())
        .collect();
    if !leaving.is_empty() {
        effects.push(Effect::DisconnectBluetooth(leaving));
    }
}

fn cancel_idle(state: &mut DeviceState, effects: &mut Vec<Effect>) {
    state.idle_generation = state.idle_generation.wrapping_add(1);
    state.idle_armed = false;
    effects.push(Effect::CancelIdleTimer {
        generation: state.idle_generation,
    });
}

fn externally_equal(left: &DeviceState, right: &DeviceState) -> bool {
    left.operating_mode == right.operating_mode
        && left.playback == right.playback
        && left.amplifier == right.amplifier
        && left.amplifier_fault_asserted == right.amplifier_fault_asserted
        && left.display == right.display
        && left.presets == right.presets
        && left.device_name == right.device_name
        && left.standby_after == right.standby_after
        && left.night == right.night
        && left.night_level == right.night_level
        && left.confirmation == right.confirmation
        && left.bluetooth_pairing == right.bluetooth_pairing
        && left.bluetooth_pairing_window == right.bluetooth_pairing_window
        && left.bluetooth_devices == right.bluetooth_devices
        && left.bluetooth_stays == right.bluetooth_stays
        && left.wifi_setup == right.wifi_setup
        && left.degraded == right.degraded
}

fn set_degraded(
    state: &mut DeviceState,
    subsystem: Subsystem,
    code: impl Into<String>,
    detail: impl Into<String>,
) {
    state.degraded.insert(
        subsystem,
        DegradedReason {
            code: code.into(),
            detail: detail.into(),
        },
    );
}

fn refresh_amplifier_state(state: &mut DeviceState) {
    state.amplifier = if state.amplifier_fault_asserted {
        AmplifierState::Fault
    } else {
        state.amplifier_output_state
    };
}
