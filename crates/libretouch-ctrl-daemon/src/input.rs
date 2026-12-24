use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use evdev::{Device, EventType, KeyCode};
use libretouch_ctrl_core::{Command, CommandOrigin, Event, PresetSlot, VolumeDirection};
use tokio::sync::mpsc;

use crate::config::{InputChordConfig, InputConfig, InputDeviceConfig};
use crate::coordinator::CoordinatorHandle;

#[derive(Clone, Debug, Eq, PartialEq)]
enum Action {
    TogglePower,
    PlayPause,
    Next,
    Previous,
    Volume(VolumeDirection),
    SelectSource(String),
    Preset(PresetSlot),
    BeginBluetoothPairing,
    BeginWifiSetup,
    CancelForeground,
    FeedbackDown,
    FeedbackUp,
}

impl Action {
    fn command(&self) -> Command {
        match self {
            Self::TogglePower => Command::TogglePower,
            Self::PlayPause => Command::PlayPause,
            Self::Next => Command::Next,
            Self::Previous => Command::Previous,
            Self::Volume(direction) => Command::AdjustVolume(*direction),
            Self::SelectSource(source) => Command::SelectSource(source.clone()),
            Self::Preset(slot) => Command::SelectPreset(*slot),
            Self::BeginBluetoothPairing => Command::BeginBluetoothPairing,
            Self::BeginWifiSetup => Command::BeginWifiSetup,
            // Feedback remains reserved until Batahola defines a rating command. Treat it as
            // foreground cancellation so it can still dismiss a modal screen such as pairing.
            Self::CancelForeground | Self::FeedbackDown | Self::FeedbackUp => {
                Command::CancelForeground
            }
        }
    }

    fn repeats(&self) -> bool {
        matches!(self, Self::Volume(_))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum KeyTransition {
    Press,
    Repeat,
    Release,
}

#[derive(Clone, Debug)]
struct Chord {
    keys: BTreeSet<KeyCode>,
    action: Action,
}

#[derive(Clone, Debug)]
struct HeldKey {
    pressed_at: Instant,
    long_fired: bool,
    suppressed: bool,
}

#[derive(Clone, Debug)]
struct Interpreter {
    short: BTreeMap<KeyCode, Action>,
    long: BTreeMap<KeyCode, Action>,
    chords: Vec<Chord>,
    chord_threshold: Duration,
    long_threshold: Duration,
    held: BTreeMap<KeyCode, HeldKey>,
}

impl Interpreter {
    fn from_config(config: &InputConfig) -> Result<Self, String> {
        Ok(Self {
            short: parse_map(&config.key_map)?,
            long: parse_map(&config.long_press_map)?,
            chords: config
                .chords
                .iter()
                .map(parse_chord)
                .collect::<Result<_, _>>()?,
            chord_threshold: Duration::from_millis(config.chord_threshold_milliseconds),
            long_threshold: Duration::from_millis(config.long_press_milliseconds),
            held: BTreeMap::new(),
        })
    }

    fn event(&mut self, key: KeyCode, transition: KeyTransition, now: Instant) -> Vec<Action> {
        match transition {
            KeyTransition::Press => self.press(key, now),
            KeyTransition::Repeat => self.repeat(key),
            KeyTransition::Release => self.release(key),
        }
    }

    fn press(&mut self, key: KeyCode, now: Instant) -> Vec<Action> {
        if self.held.contains_key(&key) {
            return Vec::new();
        }
        self.held.insert(
            key,
            HeldKey {
                pressed_at: now,
                long_fired: false,
                suppressed: false,
            },
        );
        for chord in &self.chords {
            if chord.keys.iter().all(|key| self.held.contains_key(key)) {
                let (earliest, latest) = chord
                    .keys
                    .iter()
                    .filter_map(|key| self.held.get(key).map(|held| held.pressed_at))
                    .fold((now, now), |(min, max), time| {
                        (min.min(time), max.max(time))
                    });
                let spread = latest.duration_since(earliest);
                if spread <= self.chord_threshold {
                    tracing::info!(?chord.keys, action = ?chord.action, "chord fired");
                    for component in &chord.keys {
                        if let Some(held) = self.held.get_mut(component) {
                            held.suppressed = true;
                        }
                    }
                    return vec![chord.action.clone()];
                }
                // Every key was down, so the gesture was attempted and only
                // the timing missed.  Without this the user gets no feedback
                // at all and cannot tell "wrong keys" from "too slow".
                tracing::info!(
                    ?chord.keys,
                    spread_ms = spread.as_millis(),
                    threshold_ms = self.chord_threshold.as_millis(),
                    "chord keys all held but pressed too far apart; raise input.chord_threshold_milliseconds"
                );
            }
        }
        Vec::new()
    }

    fn repeat(&self, key: KeyCode) -> Vec<Action> {
        let Some(held) = self.held.get(&key) else {
            return Vec::new();
        };
        if held.suppressed || held.long_fired {
            return Vec::new();
        }
        self.short
            .get(&key)
            .filter(|action| action.repeats())
            .cloned()
            .into_iter()
            .collect()
    }

    fn release(&mut self, key: KeyCode) -> Vec<Action> {
        let Some(held) = self.held.remove(&key) else {
            return Vec::new();
        };
        if held.suppressed || held.long_fired {
            Vec::new()
        } else {
            self.short.get(&key).cloned().into_iter().collect()
        }
    }

    fn fire_long_presses(&mut self, now: Instant) -> Vec<Action> {
        let mut actions = Vec::new();
        for (key, held) in &mut self.held {
            if !held.suppressed
                && !held.long_fired
                && now.duration_since(held.pressed_at) >= self.long_threshold
                && let Some(action) = self.long.get(key)
            {
                held.long_fired = true;
                actions.push(action.clone());
            }
        }
        actions
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.held
            .iter()
            .filter(|(key, held)| {
                !held.suppressed && !held.long_fired && self.long.contains_key(key)
            })
            .map(|(_, held)| held.pressed_at + self.long_threshold)
            .min()
    }

    fn device_removed(&mut self) {
        self.held.clear();
    }
}

pub fn validate_config(config: &InputConfig) -> Result<(), String> {
    if config.scan_interval_milliseconds == 0 {
        return Err("input.scan_interval_milliseconds must be greater than zero".into());
    }
    if !(20..=1_000).contains(&config.chord_threshold_milliseconds) {
        return Err("input.chord_threshold_milliseconds must be in 20..=1000".into());
    }
    if !(100..=10_000).contains(&config.long_press_milliseconds) {
        return Err("input.long_press_milliseconds must be in 100..=10000".into());
    }
    if config.devices.is_empty() {
        return Err("input.devices must contain at least one device rule".into());
    }
    for device in &config.devices {
        if device.name.trim().is_empty() {
            return Err("input device names must be non-empty".into());
        }
        parse_origin(&device.origin)?;
        if device.required_keys.is_empty() {
            return Err(format!(
                "input device '{}' must require capabilities",
                device.name
            ));
        }
        for key in &device.required_keys {
            parse_key(key)?;
        }
    }
    let interpreter = Interpreter::from_config(config)?;
    for chord in &interpreter.chords {
        if chord.keys.len() < 2 {
            return Err("input chords must contain at least two distinct keys".into());
        }
    }
    Ok(())
}

pub fn spawn(config: InputConfig, coordinator: CoordinatorHandle) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run(config, coordinator, PathBuf::from("/dev/input")))
}

async fn run(config: InputConfig, coordinator: CoordinatorHandle, directory: PathBuf) {
    // The keys of the device itself are spread over several input devices, and
    // a chord may span them, so those share one interpreter. The remote has
    // its own: it sends the same codes.
    let interpreter = match Interpreter::from_config(&config) {
        Ok(interpreter) => interpreter,
        Err(error) => {
            tracing::error!(%error, "validated input configuration became invalid");
            return;
        }
    };
    let remote = Arc::new(Mutex::new(interpreter.clone()));
    let keypad = Arc::new(Mutex::new(interpreter));
    let (finished_sender, mut finished_receiver) = mpsc::channel::<PathBuf>(32);
    let mut open = HashSet::new();
    let mut last_available = None;
    // The matched set as of the last scan, so a device appearing or vanishing
    // is reported once instead of on every rescan.
    let mut last_matched: Option<Vec<PathBuf>> = None;
    loop {
        while let Ok(path) = finished_receiver.try_recv() {
            open.remove(&path);
        }
        let matches = discover(&directory, &config.devices);
        let mut current: Vec<_> = matches.iter().map(|found| found.path.clone()).collect();
        current.sort();
        if last_matched.as_ref() != Some(&current) {
            tracing::info!(
                devices = ?current.iter().map(|path| path.display().to_string()).collect::<Vec<_>>(),
                "matched input devices changed"
            );
            last_matched = Some(current);
        }
        let available = !matches.is_empty();
        if last_available != Some(available) {
            let status = if available {
                libretouch_ctrl_core::AdapterStatus::Available
            } else {
                libretouch_ctrl_core::AdapterStatus::Unavailable(
                    libretouch_ctrl_core::EffectError::unavailable(
                        "no configured evdev device matches its name and capabilities",
                    ),
                )
            };
            if coordinator
                .send(Event::AdapterStatus {
                    subsystem: libretouch_ctrl_core::Subsystem::Input,
                    status,
                })
                .await
                .is_err()
            {
                return;
            }
            last_available = Some(available);
        }
        for matched in matches {
            if open.insert(matched.path.clone()) {
                let path = matched.path.clone();
                let sender = finished_sender.clone();
                let coordinator = coordinator.clone();
                let interpreter = if matched.origin == CommandOrigin::Ir {
                    remote.clone()
                } else {
                    keypad.clone()
                };
                tokio::spawn(async move {
                    if let Err(error) = read_device(&matched, &interpreter, coordinator).await {
                        lock(&interpreter).device_removed();
                        tracing::warn!(device = %path.display(), %error, "input device disconnected");
                    }
                    let _ = sender.send(path).await;
                });
            }
        }
        tokio::time::sleep(Duration::from_millis(config.scan_interval_milliseconds)).await;
    }
}

#[derive(Clone, Debug)]
struct MatchedDevice {
    path: PathBuf,
    origin: CommandOrigin,
}

fn discover(directory: &Path, rules: &[InputDeviceConfig]) -> Vec<MatchedDevice> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("event"))
        })
        .filter_map(|path| {
            // Every failure below used to be swallowed by `.ok()?`, which made
            // "cannot open the node" and "no rule matches this device" produce
            // the identical symptom: nothing happens and nothing is logged.
            // They have completely different fixes, so they are now told
            // apart.
            let device = match Device::open(&path) {
                Ok(device) => device,
                Err(error) => {
                    tracing::warn!(device = %path.display(), %error, "cannot open evdev node");
                    return None;
                }
            };
            let name = device.name().unwrap_or("<unnamed>").to_owned();
            let Some(keys) = device.supported_keys() else {
                tracing::debug!(device = %path.display(), name, "device reports no key capability");
                return None;
            };
            let Some(rule) = rules
                .iter()
                .find(|rule| matches_rule(device.name(), keys, rule))
            else {
                // The name is the thing that has to match exactly, so print it
                // next to what was configured -- this is the log line that
                // tells you a device is called something other than you think.
                tracing::debug!(
                    device = %path.display(),
                    name,
                    configured = ?rules.iter().map(|rule| rule.name.as_str()).collect::<Vec<_>>(),
                    "no configured rule matches this device"
                );
                return None;
            };
            match parse_origin(&rule.origin) {
                // debug, not info: discover() re-runs every
                // input.scan_interval_milliseconds (1 s by default), so an
                // info! here is three lines a second forever.  The scan loop
                // logs the matched set once, and again only when it changes.
                Ok(origin) => {
                    tracing::debug!(device = %path.display(), name, ?origin, "input device matched");
                    Some(MatchedDevice { path, origin })
                }
                Err(error) => {
                    tracing::warn!(name, origin = %rule.origin, %error, "invalid origin in config");
                    None
                }
            }
        })
        .collect()
}

fn matches_rule(
    name: Option<&str>,
    keys: &evdev::AttributeSetRef<KeyCode>,
    rule: &InputDeviceConfig,
) -> bool {
    name == Some(rule.name.as_str())
        && rule
            .required_keys
            .iter()
            .filter_map(|key| parse_key(key).ok())
            .all(|key| keys.contains(key))
}

fn lock(interpreter: &Mutex<Interpreter>) -> MutexGuard<'_, Interpreter> {
    interpreter.lock().expect("interpreter lock poisoned")
}

async fn read_device(
    device: &MatchedDevice,
    interpreter: &Mutex<Interpreter>,
    coordinator: CoordinatorHandle,
) -> std::io::Result<()> {
    let mut events = Device::open(&device.path)?.into_event_stream()?;
    loop {
        let deadline = lock(interpreter).next_deadline();
        tokio::select! {
            event = events.next_event() => {
                let event = event?;
                if event.event_type() != EventType::KEY {
                    continue;
                }
                let transition = match event.value() {
                    0 => KeyTransition::Release,
                    1 => KeyTransition::Press,
                    2 => KeyTransition::Repeat,
                    _ => continue,
                };
                let code = KeyCode::new(event.code());
                let actions = lock(interpreter).event(code, transition, Instant::now());
                // The raw key, before any mapping: this is what separates "the
                // button is not reaching us" from "the button arrives and maps
                // to nothing".  A key with no mapping is silent otherwise.
                tracing::debug!(
                    key = ?code,
                    ?transition,
                    device = %device.path.display(),
                    actions = actions.len(),
                    "key event"
                );
                dispatch_actions(actions, &device.origin, &coordinator).await;
            }
            () = sleep_until(deadline), if deadline.is_some() => {
                let actions = lock(interpreter).fire_long_presses(Instant::now());
                dispatch_actions(actions, &device.origin, &coordinator).await;
            }
        }
        if coordinator.subscribe().has_changed().is_err() {
            lock(interpreter).device_removed();
            return Ok(());
        }
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
    }
}

async fn dispatch_actions(
    actions: Vec<Action>,
    origin: &CommandOrigin,
    coordinator: &CoordinatorHandle,
) {
    for action in actions {
        if coordinator.send(Event::Activity).await.is_err() {
            return;
        }
        let command = action.command();
        tracing::info!(?action, ?command, ?origin, "input command");
        if coordinator.command(command, origin.clone()).await.is_err() {
            return;
        }
    }
}

fn parse_map(map: &BTreeMap<String, String>) -> Result<BTreeMap<KeyCode, Action>, String> {
    map.iter()
        .map(|(key, action)| Ok((parse_key(key)?, parse_action(action)?)))
        .collect()
}

fn parse_chord(chord: &InputChordConfig) -> Result<Chord, String> {
    Ok(Chord {
        keys: chord
            .keys
            .iter()
            .map(|key| parse_key(key))
            .collect::<Result<_, _>>()?,
        action: parse_action(&chord.action)?,
    })
}

fn parse_origin(origin: &str) -> Result<CommandOrigin, String> {
    match origin {
        "keypad" => Ok(CommandOrigin::Keypad),
        "ir" => Ok(CommandOrigin::Ir),
        _ => Err(format!("unknown input origin '{origin}'")),
    }
}

fn parse_action(action: &str) -> Result<Action, String> {
    match action {
        "toggle_power" => Ok(Action::TogglePower),
        "play_pause" => Ok(Action::PlayPause),
        "next" => Ok(Action::Next),
        "previous" => Ok(Action::Previous),
        "volume_up" => Ok(Action::Volume(VolumeDirection::Up)),
        "volume_down" => Ok(Action::Volume(VolumeDirection::Down)),
        "begin_bluetooth_pairing" => Ok(Action::BeginBluetoothPairing),
        "begin_wifi_setup" => Ok(Action::BeginWifiSetup),
        "cancel_foreground" => Ok(Action::CancelForeground),
        "feedback_down" => Ok(Action::FeedbackDown),
        "feedback_up" => Ok(Action::FeedbackUp),
        _ if action.starts_with("select_source:") => {
            let source = action.trim_start_matches("select_source:");
            if source.trim().is_empty() {
                Err("select_source action requires a non-empty source id".into())
            } else {
                Ok(Action::SelectSource(source.into()))
            }
        }
        _ if action.starts_with("preset:") => {
            let slot = action
                .trim_start_matches("preset:")
                .parse::<u8>()
                .ok()
                .and_then(PresetSlot::new)
                .ok_or_else(|| format!("invalid preset action '{action}'"))?;
            Ok(Action::Preset(slot))
        }
        _ => Err(format!("unknown input action '{action}'")),
    }
}

fn parse_key(key: &str) -> Result<KeyCode, String> {
    let code = match key {
        "KEY_POWER" => KeyCode::KEY_POWER,
        "KEY_MODE" => KeyCode::KEY_MODE,
        "KEY_AUX" => KeyCode::KEY_AUX,
        "KEY_1" => KeyCode::KEY_1,
        "KEY_2" => KeyCode::KEY_2,
        "KEY_3" => KeyCode::KEY_3,
        "KEY_4" => KeyCode::KEY_4,
        "KEY_5" => KeyCode::KEY_5,
        "KEY_6" => KeyCode::KEY_6,
        "KEY_NUMERIC_1" => KeyCode::KEY_NUMERIC_1,
        "KEY_NUMERIC_2" => KeyCode::KEY_NUMERIC_2,
        "KEY_NUMERIC_3" => KeyCode::KEY_NUMERIC_3,
        "KEY_NUMERIC_4" => KeyCode::KEY_NUMERIC_4,
        "KEY_NUMERIC_5" => KeyCode::KEY_NUMERIC_5,
        "KEY_NUMERIC_6" => KeyCode::KEY_NUMERIC_6,
        "KEY_VOLUMEUP" => KeyCode::KEY_VOLUMEUP,
        "KEY_VOLUMEDOWN" => KeyCode::KEY_VOLUMEDOWN,
        "KEY_PLAYPAUSE" => KeyCode::KEY_PLAYPAUSE,
        "KEY_PREVIOUSSONG" => KeyCode::KEY_PREVIOUSSONG,
        "KEY_NEXTSONG" => KeyCode::KEY_NEXTSONG,
        "KEY_PROG1" => KeyCode::KEY_PROG1,
        "KEY_PROG2" => KeyCode::KEY_PROG2,
        _ => return Err(format!("unknown input key '{key}'")),
    };
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use evdev::AttributeSet;

    fn interpreter() -> Interpreter {
        let mut config = InputConfig::default();
        config
            .long_press_map
            .insert("KEY_MODE".into(), "cancel_foreground".into());
        config
            .long_press_map
            .insert("KEY_AUX".into(), "begin_bluetooth_pairing".into());
        config.chords.push(InputChordConfig {
            keys: vec!["KEY_PROG1".into(), "KEY_PROG2".into()],
            action: "cancel_foreground".into(),
        });
        Interpreter::from_config(&config).unwrap()
    }

    #[test]
    fn short_press_is_emitted_on_release() {
        let now = Instant::now();
        let mut input = interpreter();
        assert!(
            input
                .event(KeyCode::KEY_MODE, KeyTransition::Press, now)
                .is_empty()
        );
        assert_eq!(
            input.event(KeyCode::KEY_MODE, KeyTransition::Release, now),
            vec![Action::TogglePower]
        );
    }

    #[test]
    fn long_press_suppresses_short_press() {
        let now = Instant::now();
        let mut input = interpreter();
        input.event(KeyCode::KEY_MODE, KeyTransition::Press, now);
        assert_eq!(
            input.fire_long_presses(now + Duration::from_millis(800)),
            vec![Action::CancelForeground]
        );
        assert!(
            input
                .event(KeyCode::KEY_MODE, KeyTransition::Release, now)
                .is_empty()
        );
    }

    #[test]
    fn aux_long_press_opens_bluetooth_pairing_without_selecting_aux() {
        let now = Instant::now();
        let mut input = interpreter();
        input.event(KeyCode::KEY_AUX, KeyTransition::Press, now);
        assert_eq!(
            input.fire_long_presses(now + Duration::from_millis(800)),
            vec![Action::BeginBluetoothPairing]
        );
        assert!(
            input
                .event(KeyCode::KEY_AUX, KeyTransition::Release, now)
                .is_empty()
        );
    }

    #[test]
    fn chord_suppresses_both_component_short_presses() {
        let now = Instant::now();
        let mut input = interpreter();
        input.event(KeyCode::KEY_PROG1, KeyTransition::Press, now);
        assert_eq!(
            input.event(
                KeyCode::KEY_PROG2,
                KeyTransition::Press,
                now + Duration::from_millis(100)
            ),
            vec![Action::CancelForeground]
        );
        assert!(
            input
                .event(KeyCode::KEY_PROG1, KeyTransition::Release, now)
                .is_empty()
        );
        assert!(
            input
                .event(KeyCode::KEY_PROG2, KeyTransition::Release, now)
                .is_empty()
        );
    }

    #[test]
    fn only_volume_accepts_kernel_repeats() {
        let now = Instant::now();
        let mut input = interpreter();
        input.event(KeyCode::KEY_VOLUMEUP, KeyTransition::Press, now);
        assert_eq!(
            input.event(KeyCode::KEY_VOLUMEUP, KeyTransition::Repeat, now),
            vec![Action::Volume(VolumeDirection::Up)]
        );
        input.event(KeyCode::KEY_PLAYPAUSE, KeyTransition::Press, now);
        assert!(
            input
                .event(KeyCode::KEY_PLAYPAUSE, KeyTransition::Repeat, now)
                .is_empty()
        );
    }

    #[test]
    fn reserved_feedback_keys_can_cancel_a_foreground_screen() {
        assert_eq!(Action::FeedbackDown.command(), Command::CancelForeground);
        assert_eq!(Action::FeedbackUp.command(), Command::CancelForeground);
    }

    #[test]
    fn removal_discards_pending_keys_without_commands() {
        let now = Instant::now();
        let mut input = interpreter();
        input.event(KeyCode::KEY_MODE, KeyTransition::Press, now);
        input.device_removed();
        assert!(
            input
                .event(KeyCode::KEY_MODE, KeyTransition::Release, now)
                .is_empty()
        );
        assert!(
            input
                .fire_long_presses(now + Duration::from_secs(2))
                .is_empty()
        );
    }

    #[test]
    fn validation_rejects_identity_without_capabilities() {
        let mut config = InputConfig {
            enabled: true,
            ..InputConfig::default()
        };
        config.devices[0].required_keys.clear();
        assert!(
            validate_config(&config)
                .unwrap_err()
                .contains("capabilities")
        );
    }

    #[test]
    fn device_rule_requires_both_identity_and_capabilities() {
        let rule = InputDeviceConfig {
            name: "LibreTouch IR Remote".into(),
            origin: "ir".into(),
            required_keys: vec!["KEY_MODE".into(), "KEY_PLAYPAUSE".into()],
        };
        let mut keys = AttributeSet::<KeyCode>::new();
        keys.insert(KeyCode::KEY_MODE);
        assert!(!matches_rule(Some(&rule.name), &keys, &rule));
        keys.insert(KeyCode::KEY_PLAYPAUSE);
        assert!(matches_rule(Some(&rule.name), &keys, &rule));
        assert!(!matches_rule(Some("wrong device"), &keys, &rule));
    }
}
