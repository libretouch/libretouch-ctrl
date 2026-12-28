//! `org.libretouch.Control1`: the device functions of this daemon, for local
//! clients such as libretouch-http.
//!
//! Every call becomes a [`Command`] with [`CommandOrigin::Bus`], so the bus
//! is subject to the same policy as the keys and the API. Properties are read
//! from the coordinator's published state and signalled when it changes.

use std::time::Duration;

use libretouch_control_ipc::{
    BluetoothDevice, PresetEntry, WifiNetwork, WifiStatus, mode, outcome,
};
use libretouch_ctrl_core::{
    Command, CommandOrigin, ConfirmationOutcome, DeviceState, DisplayState, NightMode,
    OperatingMode, PairingCode, Preset, PresetSlot,
};
use tokio::sync::broadcast;
use zbus::object_server::SignalEmitter;
use zbus::{Connection, fdo, interface};

use crate::coordinator::CoordinatorHandle;
use crate::wifi::{WifiError, WifiHandle};

/// Fixed facts about the device, read once at startup.
#[derive(Clone, Debug, Default)]
pub struct DeviceInfo {
    pub product: String,
    pub variant: String,
    pub version: String,
}

impl DeviceInfo {
    /// Read the product from the device tree, the variant from the kernel
    /// command line, and the version from os-release. Missing pieces stay
    /// empty.
    #[must_use]
    pub fn read() -> Self {
        let model = std::fs::read_to_string("/proc/device-tree/model").unwrap_or_default();
        let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
        let os_release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
        Self::from_sources(&model, &cmdline, &os_release)
    }

    fn from_sources(model: &str, cmdline: &str, os_release: &str) -> Self {
        // "Bose Soundtouch 20 (spotty_sm2)" -> "Soundtouch 20"
        let model = model.trim_end_matches('\0').trim();
        let product = model
            .split(" (")
            .next()
            .unwrap_or_default()
            .split_once(' ')
            .map_or(model, |(_, rest)| rest)
            .to_owned();
        let variant = cmdline
            .split_whitespace()
            .find_map(|arg| arg.strip_prefix("variant="))
            .unwrap_or_default()
            .to_owned();
        let version = os_release
            .lines()
            .find_map(|line| line.strip_prefix("VERSION_ID="))
            .map_or_else(
                || env!("CARGO_PKG_VERSION").to_owned(),
                |value| value.trim_matches('"').to_owned(),
            );
        Self {
            product,
            variant,
            version,
        }
    }
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.libretouch.Error")]
pub enum ControlError {
    #[zbus(error)]
    ZBus(zbus::Error),
    /// A confirmation is already pending.
    Busy(String),
}

#[derive(Debug)]
struct ControlService {
    coordinator: CoordinatorHandle,
    info: DeviceInfo,
    /// What the configuration says, while the user has set nothing.
    default_standby_after: Duration,
    wifi: WifiHandle,
}

impl ControlService {
    fn state(&self) -> DeviceState {
        self.coordinator.subscribe().borrow().clone()
    }

    async fn command(&self, command: Command) -> fdo::Result<()> {
        self.coordinator
            .command(command, CommandOrigin::Bus)
            .await
            .map(|_| ())
            .map_err(|error| fdo::Error::Failed(error.to_string()))
    }
}

fn slot(value: u8) -> fdo::Result<PresetSlot> {
    PresetSlot::new(value).ok_or_else(|| fdo::Error::InvalidArgs("slot must be 1..=6".into()))
}

#[allow(clippy::needless_pass_by_value)] // to fit `map_err`
fn wifi_error(error: WifiError) -> fdo::Error {
    match error {
        WifiError::Unavailable => fdo::Error::ServiceUnknown(error.to_string()),
        WifiError::Invalid(detail) => fdo::Error::InvalidArgs(detail),
        WifiError::Failed(detail) => fdo::Error::Failed(detail),
    }
}

fn mode_of(state: &DeviceState) -> &'static str {
    match state.operating_mode {
        OperatingMode::Starting => mode::STARTING,
        OperatingMode::Active | OperatingMode::LeavingStandby { .. } => mode::ACTIVE,
        OperatingMode::Standby | OperatingMode::EnteringStandby { .. } => mode::STANDBY,
    }
}

fn presets_of(state: &DeviceState) -> Vec<PresetEntry> {
    (1_u8..=6)
        .zip(state.presets.iter())
        .map(|(slot, preset)| match preset {
            None => PresetEntry {
                slot,
                source_id: String::new(),
                item_id: String::new(),
                title: String::new(),
                subtitle: String::new(),
                artwork: String::new(),
                availability: "empty".into(),
            },
            Some(preset) => PresetEntry {
                slot,
                source_id: preset.source_id.clone(),
                item_id: preset.item_id.clone(),
                title: preset.title.clone().unwrap_or_default(),
                subtitle: preset.subtitle.clone().unwrap_or_default(),
                artwork: preset.artwork.clone().unwrap_or_default(),
                availability: if state
                    .playback
                    .available_sources
                    .contains_key(&preset.source_id)
                {
                    "available"
                } else {
                    "unavailable"
                }
                .into(),
            },
        })
        .collect()
}

fn bluetooth_devices(state: &DeviceState) -> Vec<BluetoothDevice> {
    state
        .bluetooth_devices
        .iter()
        .map(|device| BluetoothDevice {
            address: device.address.clone(),
            name: device.name.clone(),
            connected: device.connected,
            stays_connected: state.bluetooth_stays.contains(&device.address),
        })
        .collect()
}

fn has_display(state: &DeviceState) -> bool {
    matches!(state.display, DisplayState::Visible | DisplayState::Blank)
}

fn bluetooth_pairing(state: &DeviceState) -> bool {
    state.bluetooth_pairing_window.is_some() || state.bluetooth_pairing.is_some()
}

// The property accessors take no await, but the interface macro requires
// them to be async.
#[allow(clippy::unused_async)]
#[interface(name = "org.libretouch.Control1")]
impl ControlService {
    #[zbus(property)]
    async fn mode(&self) -> String {
        mode_of(&self.state()).into()
    }

    async fn set_mode(&self, mode: &str) -> fdo::Result<()> {
        let active = match mode {
            mode::ACTIVE => true,
            mode::STANDBY => false,
            _ => {
                return Err(fdo::Error::InvalidArgs(
                    "mode must be \"active\" or \"standby\"".into(),
                ));
            }
        };
        self.command(Command::SetActive(active)).await
    }

    #[zbus(property)]
    async fn device_name(&self) -> String {
        self.state().device_name.unwrap_or_default()
    }

    #[zbus(property)]
    async fn set_device_name(&mut self, name: String) -> fdo::Result<()> {
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed.len() > libretouch_ctrl_core::MAX_DEVICE_NAME_BYTES
            || trimmed.chars().any(char::is_control)
        {
            return Err(fdo::Error::InvalidArgs(
                "the name must be 1 to 64 bytes without control characters".into(),
            ));
        }
        self.command(Command::SetDeviceName(trimmed.to_owned()))
            .await
    }

    #[zbus(property)]
    async fn standby_after(&self) -> u32 {
        self.state().standby_after.unwrap_or_else(|| {
            u32::try_from(self.default_standby_after.as_secs()).unwrap_or(u32::MAX)
        })
    }

    #[zbus(property)]
    async fn set_standby_after(&mut self, seconds: u32) -> fdo::Result<()> {
        if !libretouch_ctrl_core::is_valid_standby_after(seconds) {
            return Err(fdo::Error::InvalidArgs(
                "the time must be 60 to 86400 seconds, or 0 for never".into(),
            ));
        }
        self.command(Command::SetStandbyAfter(seconds)).await
    }

    #[zbus(property)]
    async fn night_mode(&self) -> libretouch_control_ipc::NightMode {
        let night = self.state().night;
        libretouch_control_ipc::NightMode {
            enabled: night.enabled,
            start: night.start,
            end: night.end,
            fade: night.fade,
            brightness: night.brightness,
            volume: night.volume,
            time_zone: night.time_zone,
        }
    }

    #[zbus(property)]
    async fn set_night_mode(
        &mut self,
        night: libretouch_control_ipc::NightMode,
    ) -> fdo::Result<()> {
        let night = NightMode {
            enabled: night.enabled,
            start: night.start,
            end: night.end,
            fade: night.fade,
            brightness: night.brightness,
            volume: night.volume,
            time_zone: night.time_zone,
        };
        if !night.is_valid() {
            return Err(fdo::Error::InvalidArgs(
                "start and end must be different times of the day, the fade 1 to 60 minutes, \
                 the brightness 1 to 100 and the volume 10 to 100 percent"
                    .into(),
            ));
        }
        if crate::night::time_zone(&night.time_zone).is_none() {
            return Err(fdo::Error::InvalidArgs("unknown time zone".into()));
        }
        self.command(Command::SetNightMode(night)).await
    }

    #[zbus(property)]
    async fn product(&self) -> String {
        self.info.product.clone()
    }

    #[zbus(property)]
    async fn variant(&self) -> String {
        self.info.variant.clone()
    }

    #[zbus(property)]
    async fn version(&self) -> String {
        self.info.version.clone()
    }

    #[zbus(property)]
    async fn has_display(&self) -> bool {
        has_display(&self.state())
    }

    #[zbus(property)]
    async fn presets(&self) -> Vec<PresetEntry> {
        presets_of(&self.state())
    }

    async fn assign_preset(
        &self,
        slot: u8,
        source_id: String,
        item_id: String,
        title: String,
        subtitle: String,
        artwork: String,
    ) -> fdo::Result<()> {
        let slot = self::slot(slot)?;
        let non_empty = |value: String| (!value.trim().is_empty()).then_some(value);
        let preset = Preset {
            source_id,
            item_id,
            title: non_empty(title),
            subtitle: non_empty(subtitle),
            artwork: non_empty(artwork),
        };
        if !preset.is_valid() {
            return Err(fdo::Error::InvalidArgs("invalid preset".into()));
        }
        self.command(Command::AssignPreset { slot, preset }).await
    }

    async fn clear_preset(&self, slot: u8) -> fdo::Result<()> {
        self.command(Command::ClearPreset(self::slot(slot)?)).await
    }

    async fn swap_presets(&self, slot: u8, other: u8) -> fdo::Result<()> {
        let swap = Command::SwapPresets(self::slot(slot)?, self::slot(other)?);
        self.command(swap).await
    }

    async fn activate_preset(&self, slot: u8) -> fdo::Result<()> {
        let slot = self::slot(slot)?;
        if self.state().presets[usize::from(slot.get() - 1)].is_none() {
            return Err(fdo::Error::InvalidArgs("the preset slot is empty".into()));
        }
        self.command(Command::SelectPreset(slot)).await
    }

    #[zbus(property)]
    async fn bluetooth_pairing(&self) -> bool {
        bluetooth_pairing(&self.state())
    }

    async fn open_bluetooth_pairing(&self) -> fdo::Result<()> {
        self.command(Command::BeginBluetoothPairing).await
    }

    #[zbus(property)]
    async fn bluetooth_devices(&self) -> Vec<BluetoothDevice> {
        bluetooth_devices(&self.state())
    }

    async fn set_bluetooth_stays_connected(&self, address: String, stays: bool) -> fdo::Result<()> {
        if !self
            .state()
            .bluetooth_devices
            .iter()
            .any(|device| device.address == address)
        {
            return Err(fdo::Error::InvalidArgs("this device is not paired".into()));
        }
        self.command(Command::SetBluetoothStays { address, stays })
            .await
    }

    #[zbus(property)]
    async fn wifi(&self) -> WifiStatus {
        self.wifi.status().borrow().clone()
    }

    async fn scan_wifi(&self) -> fdo::Result<Vec<WifiNetwork>> {
        self.wifi.scan().await.map_err(wifi_error)
    }

    async fn join_wifi(&self, ssid: String, password: String, hidden: bool) -> fdo::Result<()> {
        self.wifi
            .join(ssid, password, hidden)
            .await
            .map_err(wifi_error)
    }

    async fn forget_wifi(&self, ssid: String) -> fdo::Result<()> {
        self.wifi.forget(ssid).await.map_err(wifi_error)
    }

    async fn set_wifi_country(&self, country: String) -> fdo::Result<()> {
        self.wifi.set_country(country).await.map_err(wifi_error)
    }

    async fn request_confirmation(
        &self,
        id: String,
        name: String,
        code: String,
    ) -> Result<(), ControlError> {
        let invalid = |what: &str| ControlError::ZBus(fdo::Error::InvalidArgs(what.into()).into());
        let code = PairingCode::new(code).ok_or_else(|| invalid("code must be six digits"))?;
        if id.is_empty() || id.len() > libretouch_ctrl_core::MAX_LABEL_BYTES {
            return Err(invalid("invalid id"));
        }
        if name.trim().is_empty() || name.len() > libretouch_ctrl_core::MAX_LABEL_BYTES {
            return Err(invalid("invalid name"));
        }
        if self.state().confirmation.is_some() {
            return Err(ControlError::Busy("a confirmation is pending".into()));
        }
        self.command(Command::RequestConfirmation {
            id: id.clone(),
            name,
            code,
        })
        .await
        .map_err(|error| ControlError::ZBus(error.into()))?;
        // Another request may have won the race between the check and the
        // command; the state says whose request is pending.
        if self
            .state()
            .confirmation
            .is_some_and(|pending| pending.id == id)
        {
            Ok(())
        } else {
            Err(ControlError::Busy("a confirmation is pending".into()))
        }
    }

    async fn cancel_confirmation(&self, id: String) -> fdo::Result<()> {
        self.command(Command::CancelConfirmation { id }).await
    }

    #[zbus(signal)]
    async fn confirmation_result(
        emitter: &SignalEmitter<'_>,
        id: &str,
        result: &str,
    ) -> zbus::Result<()>;
}

fn outcome_str(value: ConfirmationOutcome) -> &'static str {
    match value {
        ConfirmationOutcome::Confirmed => outcome::CONFIRMED,
        ConfirmationOutcome::Rejected => outcome::REJECTED,
        ConfirmationOutcome::Expired => outcome::EXPIRED,
    }
}

/// Serve the interface on `connection`, request the bus name, and keep its
/// properties and signals in step with the daemon until the connection
/// closes.
pub async fn serve(
    connection: Connection,
    coordinator: CoordinatorHandle,
    info: DeviceInfo,
    default_standby_after: Duration,
    wifi: WifiHandle,
    confirmations: broadcast::Receiver<(String, ConfirmationOutcome)>,
) -> zbus::Result<()> {
    let mut states = coordinator.subscribe();
    let mut wifi_status = wifi.status();
    connection
        .object_server()
        .at(
            libretouch_control_ipc::OBJECT_PATH,
            ControlService {
                coordinator,
                info,
                default_standby_after,
                wifi,
            },
        )
        .await?;
    connection
        .request_name(libretouch_control_ipc::BUS_NAME)
        .await?;
    let iface = connection
        .object_server()
        .interface::<_, ControlService>(libretouch_control_ipc::OBJECT_PATH)
        .await?;

    let signal_iface = iface.clone();
    tokio::spawn(async move {
        let mut confirmations = confirmations;
        loop {
            match confirmations.recv().await {
                Ok((id, result)) => {
                    let _ = ControlService::confirmation_result(
                        signal_iface.signal_emitter(),
                        &id,
                        outcome_str(result),
                    )
                    .await;
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    });

    let wifi_iface = iface.clone();
    tokio::spawn(async move {
        while wifi_status.changed().await.is_ok() {
            let service = wifi_iface.get().await;
            let _ = service.wifi_changed(wifi_iface.signal_emitter()).await;
        }
    });

    let mut previous = states.borrow().clone();
    while states.changed().await.is_ok() {
        let current = states.borrow_and_update().clone();
        let emitter = iface.signal_emitter();
        let service = iface.get().await;
        if mode_of(&current) != mode_of(&previous) {
            let _ = service.mode_changed(emitter).await;
        }
        if current.device_name != previous.device_name {
            let _ = service.device_name_changed(emitter).await;
        }
        if current.standby_after != previous.standby_after {
            let _ = service.standby_after_changed(emitter).await;
        }
        if current.night != previous.night {
            let _ = service.night_mode_changed(emitter).await;
        }
        if presets_of(&current) != presets_of(&previous) {
            let _ = service.presets_changed(emitter).await;
        }
        if bluetooth_pairing(&current) != bluetooth_pairing(&previous) {
            let _ = service.bluetooth_pairing_changed(emitter).await;
        }
        if bluetooth_devices(&current) != bluetooth_devices(&previous) {
            let _ = service.bluetooth_devices_changed(emitter).await;
        }
        if has_display(&current) != has_display(&previous) {
            let _ = service.has_display_changed(emitter).await;
        }
        drop(service);
        previous = current;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_info_comes_from_the_model_cmdline_and_os_release() {
        let info = DeviceInfo::from_sources(
            "Bose Soundtouch 20 (spotty_sm2)\0",
            "console=ttyO3 variant=spotty variant_mode=normal",
            "NAME=libretouch\nVERSION_ID=\"0.3\"\n",
        );
        assert_eq!(info.product, "Soundtouch 20");
        assert_eq!(info.variant, "spotty");
        assert_eq!(info.version, "0.3");
    }

    #[test]
    fn missing_sources_leave_fields_empty_and_the_version_falls_back() {
        let info = DeviceInfo::from_sources("", "", "");
        assert_eq!(info.product, "");
        assert_eq!(info.variant, "");
        assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn a_transition_reports_its_target_mode() {
        let mut state = DeviceState::default();
        assert_eq!(mode_of(&state), mode::STARTING);
        state.operating_mode = OperatingMode::EnteringStandby {
            operation: libretouch_ctrl_core::OperationId(1),
        };
        assert_eq!(mode_of(&state), mode::STANDBY);
        state.operating_mode = OperatingMode::LeavingStandby {
            operation: libretouch_ctrl_core::OperationId(2),
            cause: libretouch_ctrl_core::WakeCause::Api,
        };
        assert_eq!(mode_of(&state), mode::ACTIVE);
    }

    #[test]
    fn presets_report_empty_available_and_unavailable_slots() {
        let mut state = DeviceState::default();
        state.presets[0] = Some(Preset {
            source_id: "radio".into(),
            item_id: "a".into(),
            title: Some("A".into()),
            subtitle: None,
            artwork: None,
        });
        state.presets[1] = Some(Preset {
            source_id: "gone".into(),
            item_id: "b".into(),
            title: None,
            subtitle: None,
            artwork: None,
        });
        state
            .playback
            .available_sources
            .insert("radio".into(), "Radio".into());
        let presets = presets_of(&state);
        assert_eq!(presets.len(), 6);
        assert_eq!(presets[0].availability, "available");
        assert_eq!(presets[0].title, "A");
        assert_eq!(presets[1].availability, "unavailable");
        assert_eq!(presets[2].availability, "empty");
        assert_eq!(presets[5].slot, 6);
    }

    mod bus {
        use std::io::{BufRead as _, BufReader};
        use std::process::{Child, Command as Process, Stdio};
        use std::sync::Arc;
        use std::time::Duration;

        use async_trait::async_trait;
        use futures_util::StreamExt as _;
        use libretouch_control_ipc::ControlProxy;
        use libretouch_ctrl_core::{Effect, Event, Policy};

        use super::super::*;
        use crate::ports::EffectDispatcher;

        struct PrivateBus {
            child: Child,
            address: String,
        }

        impl PrivateBus {
            fn start() -> Self {
                let mut child = Process::new("dbus-daemon")
                    .args(["--session", "--nofork", "--print-address=1"])
                    .stdout(Stdio::piped())
                    .spawn()
                    .expect("start private dbus-daemon");
                let mut address = String::new();
                BufReader::new(child.stdout.take().unwrap())
                    .read_line(&mut address)
                    .expect("read private bus address");
                Self {
                    child,
                    address: address.trim().to_owned(),
                }
            }

            async fn connect(&self) -> Connection {
                zbus::connection::Builder::address(self.address.as_str())
                    .build()
                    .await
                    .unwrap()
            }
        }

        impl Drop for PrivateBus {
            fn drop(&mut self) {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }

        /// Forwards confirmation outcomes the way the real ports do and
        /// ignores every other effect.
        #[derive(Debug)]
        struct Forwarder(broadcast::Sender<(String, ConfirmationOutcome)>);

        #[async_trait]
        impl EffectDispatcher for Forwarder {
            async fn execute(&self, effect: Effect, _state: DeviceState) -> Vec<Event> {
                if let Effect::ConfirmationResolved { id, outcome } = effect {
                    let _ = self.0.send((id, outcome));
                }
                Vec::new()
            }
        }

        #[tokio::test]
        async fn a_client_names_the_device_and_gets_a_confirmation_answered() {
            let bus = PrivateBus::start();
            let (sender, receiver) = broadcast::channel(4);
            let (coordinator, _task) =
                crate::coordinator::spawn(16, Policy::default(), Arc::new(Forwarder(sender)));
            let server = bus.connect().await;
            let for_server = coordinator.clone();
            tokio::spawn(async move {
                serve(
                    server,
                    for_server,
                    DeviceInfo::default(),
                    Duration::from_mins(15),
                    WifiHandle::disabled(),
                    receiver,
                )
                .await
                .unwrap();
            });

            let client = bus.connect().await;
            let control = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Ok(proxy) = ControlProxy::new(&client).await
                        && proxy.mode().await.is_ok()
                    {
                        return proxy;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the interface appears on the bus");
            assert_eq!(control.mode().await.unwrap(), "starting");

            control.set_device_name("  Kitchen ").await.unwrap();
            assert_eq!(control.device_name().await.unwrap(), "Kitchen");
            assert!(control.set_device_name("").await.is_err());

            assert_eq!(control.standby_after().await.unwrap(), 900);
            control.set_standby_after(1800).await.unwrap();
            assert_eq!(control.standby_after().await.unwrap(), 1800);
            assert!(control.set_standby_after(5).await.is_err());

            let mut night = control.night_mode().await.unwrap();
            assert!(!night.enabled);
            night.enabled = true;
            night.time_zone = "Europe/Berlin".into();
            control.set_night_mode(night.clone()).await.unwrap();
            assert_eq!(control.night_mode().await.unwrap(), night);
            for bad in [
                libretouch_control_ipc::NightMode {
                    end: night.start,
                    ..night.clone()
                },
                libretouch_control_ipc::NightMode {
                    time_zone: "Mars".into(),
                    ..night.clone()
                },
            ] {
                assert!(control.set_night_mode(bad).await.is_err());
            }

            assert_eq!(control.presets().await.unwrap().len(), 6);
            assert!(control.activate_preset(9).await.is_err());

            let mut results = control.receive_confirmation_result().await.unwrap();
            control
                .request_confirmation("enroll-1", "Phone", "123456")
                .await
                .unwrap();
            let busy = control
                .request_confirmation("enroll-2", "Laptop", "654321")
                .await
                .unwrap_err();
            assert!(busy.to_string().contains("Busy"), "{busy}");
            assert!(
                control
                    .request_confirmation("x", "Phone", "12345")
                    .await
                    .is_err()
            );

            // The person at the device presses the Aux key.
            coordinator
                .command(Command::SelectSource("aux".into()), CommandOrigin::Keypad)
                .await
                .unwrap();
            let signal = tokio::time::timeout(Duration::from_secs(5), results.next())
                .await
                .expect("the result is signalled")
                .unwrap();
            let args = signal.args().unwrap();
            assert_eq!(*args.id(), "enroll-1");
            assert_eq!(*args.result(), "confirmed");
        }
    }
}
