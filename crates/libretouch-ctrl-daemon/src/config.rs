use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use libretouch_ctrl_core::Policy;
use serde::Deserialize;
use thiserror::Error;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub device: DeviceConfig,
    #[serde(default)]
    pub batahola: BataholaConfig,
    #[serde(default)]
    pub bluetooth: BluetoothConfig,
    #[serde(default)]
    pub input: InputConfig,
    #[serde(default)]
    pub amplifier: AmplifierConfig,
    #[serde(default)]
    pub display: DisplayConfig,
    #[serde(default)]
    pub persistence: PersistenceConfig,
    #[serde(default)]
    pub api: ApiConfig,
    #[serde(default)]
    pub control: ControlConfig,
}

/// The `org.libretouch.Control1` D-Bus interface for local clients.
#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ControlConfig {
    pub enabled: bool,
    /// `"system"` or `"session"`; an explicit `address` wins over both.
    pub bus: String,
    pub address: Option<String>,
}

impl Default for ControlConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            bus: "system".into(),
            address: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BluetoothConfig {
    pub enabled: bool,
    pub reconnect_initial_milliseconds: u64,
    pub reconnect_max_seconds: u64,
    pub passkey_display_seconds: u64,
}

impl Default for BluetoothConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            reconnect_initial_milliseconds: 250,
            reconnect_max_seconds: 30,
            passkey_display_seconds: 60,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        toml::from_str("").expect("empty configuration has valid defaults")
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DeviceConfig {
    pub idle_timeout_seconds: u64,
    pub volume_step: f64,
}

impl Default for DeviceConfig {
    fn default() -> Self {
        Self {
            idle_timeout_seconds: 900,
            volume_step: 0.05,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BataholaConfig {
    pub bus: String,
    pub address: Option<String>,
    pub command_timeout_milliseconds: u64,
    pub reconnect_initial_milliseconds: u64,
    pub reconnect_max_seconds: u64,
}

impl Default for BataholaConfig {
    fn default() -> Self {
        Self {
            bus: "system".into(),
            address: None,
            command_timeout_milliseconds: 2_000,
            reconnect_initial_milliseconds: 250,
            reconnect_max_seconds: 30,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InputConfig {
    pub enabled: bool,
    pub scan_interval_milliseconds: u64,
    pub chord_threshold_milliseconds: u64,
    pub long_press_milliseconds: u64,
    pub devices: Vec<InputDeviceConfig>,
    pub key_map: BTreeMap<String, String>,
    pub long_press_map: BTreeMap<String, String>,
    pub chords: Vec<InputChordConfig>,
}

impl Default for InputConfig {
    fn default() -> Self {
        let key_map = [
            ("KEY_MODE", "toggle_power"),
            ("KEY_POWER", "toggle_power"),
            ("KEY_AUX", "select_source:aux"),
            ("KEY_1", "preset:1"),
            ("KEY_2", "preset:2"),
            ("KEY_3", "preset:3"),
            ("KEY_4", "preset:4"),
            ("KEY_5", "preset:5"),
            ("KEY_6", "preset:6"),
            ("KEY_NUMERIC_1", "preset:1"),
            ("KEY_NUMERIC_2", "preset:2"),
            ("KEY_NUMERIC_3", "preset:3"),
            ("KEY_NUMERIC_4", "preset:4"),
            ("KEY_NUMERIC_5", "preset:5"),
            ("KEY_NUMERIC_6", "preset:6"),
            ("KEY_VOLUMEUP", "volume_up"),
            ("KEY_VOLUMEDOWN", "volume_down"),
            ("KEY_PLAYPAUSE", "play_pause"),
            ("KEY_PREVIOUSSONG", "previous"),
            ("KEY_NEXTSONG", "next"),
            ("KEY_PROG1", "feedback_down"),
            ("KEY_PROG2", "feedback_up"),
        ]
        .into_iter()
        .map(|(key, action)| (key.into(), action.into()))
        .collect();
        Self {
            enabled: false,
            scan_interval_milliseconds: 1_000,
            chord_threshold_milliseconds: 120,
            long_press_milliseconds: 800,
            devices: vec![
                InputDeviceConfig {
                    name: "keypad".into(),
                    origin: "keypad".into(),
                    required_keys: vec!["KEY_MODE".into(), "KEY_VOLUMEUP".into()],
                },
                InputDeviceConfig {
                    name: "gpio-keys".into(),
                    origin: "keypad".into(),
                    required_keys: vec!["KEY_AUX".into()],
                },
                InputDeviceConfig {
                    name: "LibreTouch IR Remote".into(),
                    origin: "ir".into(),
                    required_keys: vec!["KEY_MODE".into(), "KEY_PLAYPAUSE".into()],
                },
            ],
            key_map,
            long_press_map: BTreeMap::new(),
            chords: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InputDeviceConfig {
    pub name: String,
    pub origin: String,
    pub required_keys: Vec<String>,
}

impl Default for InputDeviceConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            origin: "keypad".into(),
            required_keys: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InputChordConfig {
    pub keys: Vec<String>,
    pub action: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AmplifierConfig {
    pub enabled: bool,
    pub standby_line: String,
    pub standby_active_high: bool,
    pub fault_line: Option<String>,
    pub fault_active_high: bool,
    pub reconnect_milliseconds: u64,
}

impl Default for AmplifierConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            standby_line: "amp_enable".into(),
            standby_active_high: true,
            fault_line: Some("ampfault".into()),
            fault_active_high: true,
            reconnect_milliseconds: 1_000,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DisplayConfig {
    /// Whether to drive the panel at all.
    ///
    /// Left `true` in the shipped config even though some devices have no
    /// display: one image serves both, and the display-less case is handled
    /// at runtime -- libretouch-displayd exits when it finds no panel and
    /// every present here then fails harmlessly. Turning this off is a way to
    /// silence that, not a requirement.
    ///
    /// There is deliberately no DRM device path here. The card belongs to
    /// libretouch-displayd, which is configured on its own command line; this
    /// daemon reaches the panel over D-Bus and never opens a card.
    pub enabled: bool,
    pub reconnect_initial_milliseconds: u64,
    pub reconnect_max_seconds: u64,
    /// How long to hold the startup splash before the first state frame.
    ///
    /// Every other view follows device state, and a device that boots into
    /// standby renders a deliberately blank screen -- which looks exactly
    /// like a display that never worked at all.  The splash is the one frame
    /// drawn unconditionally, so a blank panel after boot means something is
    /// actually wrong.  Zero disables it.
    pub splash_seconds: u64,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            reconnect_initial_milliseconds: 250,
            reconnect_max_seconds: 30,
            splash_seconds: 5,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ApiConfig {
    pub enabled: bool,
    pub bind: SocketAddr,
    pub subject_alt_names: Vec<String>,
    pub pairing_window_seconds: u64,
    pub command_timeout_milliseconds: u64,
    pub max_connections: usize,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: "[::]:8443".parse().expect("static socket address is valid"),
            subject_alt_names: vec!["libretouch.local".into()],
            pairing_window_seconds: 120,
            command_timeout_milliseconds: 2_000,
            max_connections: 16,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PersistenceConfig {
    pub data_dir: PathBuf,
}

impl Default for PersistenceConfig {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("/var/lib/libretouch-ctrl"),
        }
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("could not read configuration {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid TOML configuration in {path}: {detail}")]
    Parse { path: PathBuf, detail: String },
    #[error("invalid configuration: {0}")]
    Validate(String),
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let source = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        let config: Self = parse(&source).map_err(|detail| ConfigError::Parse {
            path: path.to_owned(),
            detail,
        })?;
        config.validate()?;
        Ok(config)
    }

    #[allow(clippy::too_many_lines)] // Keeping validation in configuration order aids diagnostics.
    fn validate(&self) -> Result<(), ConfigError> {
        if self.device.idle_timeout_seconds == 0 {
            return Err(ConfigError::Validate(
                "device.idle_timeout_seconds must be greater than zero".into(),
            ));
        }
        if !self.device.volume_step.is_finite()
            || !(f64::EPSILON..=1.0).contains(&self.device.volume_step)
        {
            return Err(ConfigError::Validate(
                "device.volume_step must be finite and in 0..=1".into(),
            ));
        }
        if !matches!(self.batahola.bus.as_str(), "system" | "session") {
            return Err(ConfigError::Validate(
                "batahola.bus must be either 'system' or 'session'".into(),
            ));
        }
        if self
            .batahola
            .address
            .as_ref()
            .is_some_and(|address| address.trim().is_empty())
        {
            return Err(ConfigError::Validate(
                "batahola.address must be non-empty when set".into(),
            ));
        }
        if self.amplifier.reconnect_milliseconds == 0 {
            return Err(ConfigError::Validate(
                "amplifier.reconnect_milliseconds must be greater than zero".into(),
            ));
        }
        if self.input.enabled {
            crate::input::validate_config(&self.input).map_err(ConfigError::Validate)?;
        }
        if self.batahola.command_timeout_milliseconds == 0 {
            return Err(ConfigError::Validate(
                "batahola.command_timeout_milliseconds must be greater than zero".into(),
            ));
        }
        if self.batahola.reconnect_initial_milliseconds == 0
            || self.batahola.reconnect_max_seconds == 0
        {
            return Err(ConfigError::Validate(
                "Batahola reconnect delays must be greater than zero".into(),
            ));
        }
        if self.bluetooth.reconnect_initial_milliseconds == 0
            || self.bluetooth.reconnect_max_seconds == 0
        {
            return Err(ConfigError::Validate(
                "Bluetooth reconnect delays must be greater than zero".into(),
            ));
        }
        if !(15..=300).contains(&self.bluetooth.passkey_display_seconds) {
            return Err(ConfigError::Validate(
                "bluetooth.passkey_display_seconds must be in 15..=300".into(),
            ));
        }
        if self.amplifier.enabled && self.amplifier.standby_line.trim().is_empty() {
            return Err(ConfigError::Validate(
                "amplifier.standby_line must be a non-empty line name".into(),
            ));
        }
        if self
            .amplifier
            .fault_line
            .as_ref()
            .is_some_and(|line| line.trim().is_empty())
        {
            return Err(ConfigError::Validate(
                "amplifier.fault_line must be a non-empty line name".into(),
            ));
        }
        if self.display.reconnect_initial_milliseconds == 0
            || self.display.reconnect_max_seconds == 0
        {
            return Err(ConfigError::Validate(
                "display reconnect delays must be greater than zero".into(),
            ));
        }
        if crate::persistence::validate_data_dir(&self.persistence.data_dir).is_err() {
            return Err(ConfigError::Validate(
                "persistence.data_dir must be absolute and below filesystem root".into(),
            ));
        }
        if self.api.enabled {
            if self.api.subject_alt_names.is_empty()
                || self
                    .api
                    .subject_alt_names
                    .iter()
                    .any(|name| !valid_dns_name(name))
            {
                return Err(ConfigError::Validate(
                    "api.subject_alt_names must contain only stable ASCII DNS names".into(),
                ));
            }
            if !(30..=600).contains(&self.api.pairing_window_seconds) {
                return Err(ConfigError::Validate(
                    "api.pairing_window_seconds must be in 30..=600".into(),
                ));
            }
            if self.api.command_timeout_milliseconds == 0 {
                return Err(ConfigError::Validate(
                    "api.command_timeout_milliseconds must be greater than zero".into(),
                ));
            }
            if !(1..=128).contains(&self.api.max_connections) {
                return Err(ConfigError::Validate(
                    "api.max_connections must be in 1..=128".into(),
                ));
            }
        }
        Ok(())
    }

    pub fn policy(&self) -> Policy {
        Policy {
            idle_timeout: Duration::from_secs(self.device.idle_timeout_seconds),
            volume_step: self.device.volume_step,
            bluetooth_pairing_window: Duration::from_mins(1),
            confirmation_window: Duration::from_mins(1),
        }
    }

    pub fn batahola_runtime(&self) -> crate::batahola::RuntimeConfig {
        crate::batahola::RuntimeConfig {
            bus: match self.batahola.bus.as_str() {
                "session" => crate::batahola::Bus::Session,
                _ => crate::batahola::Bus::System,
            },
            address: self.batahola.address.clone(),
            command_timeout: Duration::from_millis(self.batahola.command_timeout_milliseconds),
            reconnect_initial: Duration::from_millis(self.batahola.reconnect_initial_milliseconds),
            reconnect_max: Duration::from_secs(self.batahola.reconnect_max_seconds),
        }
    }
}

fn valid_dns_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 253
        && name.is_ascii()
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

fn parse(source: &str) -> Result<Config, String> {
    let deserializer = toml::Deserializer::parse(source).map_err(|error| error.to_string())?;
    serde_path_to_error::deserialize(deserializer).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_conservative() {
        let config: Config = toml::from_str("").unwrap();
        assert!(!config.input.enabled);
        assert!(!config.bluetooth.enabled);
        assert!(!config.amplifier.enabled);
        assert!(!config.display.enabled);
        assert!(!config.api.enabled);
    }

    #[test]
    fn unknown_nested_key_has_useful_path() {
        let error = parse("[amplifier]\nenabled = false\noffset = 12\n").unwrap_err();
        assert!(error.contains("offset"), "{error}");
        assert!(error.contains("amplifier"), "{error}");
    }

    #[test]
    fn full_example_parses() {
        let source = include_str!("../../../packaging/libretouch-ctrl.toml");
        let config: Config = toml::from_str(source).unwrap();
        config.validate().unwrap();
        assert_eq!(config.amplifier.standby_line, "amp_enable");
        assert!(config.bluetooth.enabled);
    }

    #[test]
    fn filesystem_root_persistence_path_is_rejected() {
        let config: Config = toml::from_str("[persistence]\ndata_dir = '/'\n").unwrap();
        let error = config.validate().unwrap_err().to_string();
        assert!(
            error.contains("absolute and below filesystem root"),
            "{error}"
        );

        let config: Config = toml::from_str("[persistence]\ndata_dir = '.'\n").unwrap();
        let error = config.validate().unwrap_err().to_string();
        assert!(
            error.contains("absolute and below filesystem root"),
            "{error}"
        );
    }
}
