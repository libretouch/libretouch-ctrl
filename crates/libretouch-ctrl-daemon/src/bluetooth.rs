//! BlueZ pairing policy and front-panel Bluetooth indication.
//!
//! Batahola owns Bluetooth audio. This adapter owns the appliance policy:
//! BlueZ is pairable and discoverable only during the physical-button window,
//! passkeys go through the serialized display state, and Bluetooth LEDs show
//! pairing (blink) or a connected phone (solid).

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use libretouch_ctrl_core::{
    AdapterStatus, EffectError, Event, OperationId, PairingCode, Subsystem,
};
use zbus::fdo;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue};
use zbus::{Connection, interface};

use crate::config::BluetoothConfig;
use crate::coordinator::CoordinatorHandle;

const AGENT_PATH: &str = "/org/libretouch/BluetoothAgent";
const ADAPTER_PATH: &str = "/org/bluez/hci0";
const ADAPTER_PATH_FILE: &str = "/run/libretouch-bluetooth/adapter-path";
const BLUEZ_SERVICE: &str = "org.bluez";
const CAPABILITY: &str = "DisplayYesNo";
const DEVICE_INTERFACE: &str = "org.bluez.Device1";
const LED_ROOT: &str = "/sys/class/leds";
static NEXT_OPERATION: AtomicU64 = AtomicU64::new(1);

#[zbus::proxy(
    interface = "org.bluez.AgentManager1",
    default_service = "org.bluez",
    default_path = "/org/bluez"
)]
trait AgentManager {
    fn register_agent(&self, agent: ObjectPath<'_>, capability: &str) -> zbus::Result<()>;
    fn request_default_agent(&self, agent: ObjectPath<'_>) -> zbus::Result<()>;
}

#[zbus::proxy(interface = "org.bluez.Adapter1", default_service = "org.bluez")]
trait Adapter {
    #[zbus(property)]
    fn set_alias(&self, alias: &str) -> zbus::Result<()>;
    #[zbus(property)]
    fn set_discoverable(&self, discoverable: bool) -> zbus::Result<()>;
    #[zbus(property)]
    fn set_pairable(&self, pairable: bool) -> zbus::Result<()>;
}

#[zbus::proxy(interface = "org.bluez.Device1", default_service = "org.bluez")]
trait Device {
    #[zbus(property)]
    fn paired(&self) -> zbus::Result<bool>;

    #[zbus(property)]
    fn set_trusted(&self, trusted: bool) -> zbus::Result<()>;
}

#[derive(Clone, Copy, Debug)]
struct PairingWindow {
    operation: OperationId,
    expires: Instant,
}

#[derive(Debug)]
struct Inner {
    config: BluetoothConfig,
    coordinator: Mutex<Option<CoordinatorHandle>>,
    window: Mutex<Option<PairingWindow>>,
    started: AtomicBool,
}

#[derive(Clone)]
pub struct BluetoothManager {
    inner: Arc<Inner>,
}

impl fmt::Debug for BluetoothManager {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BluetoothManager")
            .field("enabled", &self.inner.config.enabled)
            .finish_non_exhaustive()
    }
}

impl BluetoothManager {
    #[must_use]
    pub fn new(config: BluetoothConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                coordinator: Mutex::new(None),
                window: Mutex::new(None),
                started: AtomicBool::new(false),
            }),
        }
    }

    pub fn attach_coordinator(&self, coordinator: CoordinatorHandle) {
        *self
            .inner
            .coordinator
            .lock()
            .expect("Bluetooth coordinator lock poisoned") = Some(coordinator);
        if !self.inner.started.swap(true, Ordering::AcqRel) {
            tokio::spawn(run(self.clone()));
        }
    }

    pub fn open_pairing(&self, operation: OperationId, duration: Duration) {
        let window = PairingWindow {
            operation,
            expires: Instant::now() + duration,
        };
        *self
            .inner
            .window
            .lock()
            .expect("Bluetooth window lock poisoned") = Some(window);
        tracing::info!(
            seconds = duration.as_secs(),
            "Bluetooth pairing window opened"
        );

        let manager = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(duration).await;
            manager.close_pairing(operation).await;
        });
    }

    pub async fn close_pairing(&self, operation: OperationId) {
        let close = {
            let mut current = self
                .inner
                .window
                .lock()
                .expect("Bluetooth window lock poisoned");
            if current.is_some_and(|active| active.operation == operation) {
                *current = None;
                true
            } else {
                false
            }
        };
        if close {
            tracing::info!("Bluetooth pairing window closed");
            if let Some(coordinator) = self.coordinator() {
                let _ = coordinator
                    .send(Event::BluetoothPairingWindowClosed { operation })
                    .await;
            }
        }
    }

    async fn close_current_pairing(&self) {
        let operation = self
            .inner
            .window
            .lock()
            .expect("Bluetooth window lock poisoned")
            .map(|window| window.operation);
        if let Some(operation) = operation {
            self.close_pairing(operation).await;
        }
    }

    fn coordinator(&self) -> Option<CoordinatorHandle> {
        self.inner
            .coordinator
            .lock()
            .expect("Bluetooth coordinator lock poisoned")
            .clone()
    }

    fn pairing_open(&self) -> bool {
        self.inner
            .window
            .lock()
            .expect("Bluetooth window lock poisoned")
            .is_some_and(|window| window.expires > Instant::now())
    }
}

#[derive(Clone, Debug)]
struct PairingAgent {
    connection: Connection,
    coordinator: CoordinatorHandle,
    current: Arc<Mutex<Option<DisplayedPairing>>>,
    display_duration: Duration,
    manager: BluetoothManager,
}

#[derive(Clone, Debug)]
struct DisplayedPairing {
    operation: OperationId,
    device: OwnedObjectPath,
}

impl PairingAgent {
    async fn show(&self, device: ObjectPath<'_>, passkey: u32) {
        let operation = OperationId(NEXT_OPERATION.fetch_add(1, Ordering::Relaxed));
        *self
            .current
            .lock()
            .expect("Bluetooth pairing display lock poisoned") = Some(DisplayedPairing {
            operation,
            device: device.into(),
        });
        let passkey = PairingCode::new(format!("{:06}", passkey % 1_000_000))
            .expect("a zero-padded six-digit passkey is valid");
        tracing::info!(
            seconds = self.display_duration.as_secs(),
            "Bluetooth passkey displayed"
        );
        tracing::debug!(passkey = %passkey.expose(), "Bluetooth passkey issued");
        if self
            .coordinator
            .send(Event::BluetoothPairingOpened { operation, passkey })
            .await
            .is_err()
        {
            return;
        }

        let coordinator = self.coordinator.clone();
        let current = Arc::clone(&self.current);
        let duration = self.display_duration;
        tokio::spawn(async move {
            tokio::time::sleep(duration).await;
            let close = {
                let mut current = current
                    .lock()
                    .expect("Bluetooth pairing display lock poisoned");
                if current
                    .as_ref()
                    .is_some_and(|displayed| displayed.operation == operation)
                {
                    *current = None;
                    true
                } else {
                    false
                }
            };
            if close {
                let _ = coordinator
                    .send(Event::BluetoothPairingClosed { operation })
                    .await;
            }
        });
    }

    async fn clear(&self) {
        let displayed = self
            .current
            .lock()
            .expect("Bluetooth pairing display lock poisoned")
            .take();
        if let Some(displayed) = displayed {
            let _ = self
                .coordinator
                .send(Event::BluetoothPairingClosed {
                    operation: displayed.operation,
                })
                .await;
        }
    }

    async fn finish_if_paired(&self) -> zbus::Result<()> {
        let device = self
            .current
            .lock()
            .expect("Bluetooth pairing display lock poisoned")
            .as_ref()
            .map(|displayed| displayed.device.clone());
        let Some(device) = device else {
            return Ok(());
        };
        let proxy = DeviceProxy::builder(&self.connection)
            .path(device)?
            .build()
            .await?;
        if proxy.paired().await? {
            tracing::info!("Bluetooth pairing completed; clearing passkey display");
            self.finish().await;
        }
        Ok(())
    }

    async fn finish(&self) {
        // Close the window first so clearing the PIN cannot briefly reveal the
        // ready screen again after a successful authorization.
        self.manager.close_current_pairing().await;
        self.clear().await;
    }

    async fn trust(&self, device: ObjectPath<'_>) -> fdo::Result<()> {
        let proxy = DeviceProxy::builder(&self.connection)
            .path(device)
            .map_err(|error| fdo::Error::InvalidArgs(error.to_string()))?
            .build()
            .await
            .map_err(|error| fdo::Error::Failed(error.to_string()))?;
        proxy
            .set_trusted(true)
            .await
            .map_err(|error| fdo::Error::Failed(error.to_string()))
    }
}

#[allow(clippy::unused_async)]
#[interface(name = "org.bluez.Agent1")]
impl PairingAgent {
    async fn release(&self) {
        self.clear().await;
    }

    async fn request_pin_code(&self, device: ObjectPath<'_>) -> String {
        let passkey = rand::random_range(0_u32..1_000_000);
        self.show(device, passkey).await;
        format!("{passkey:06}")
    }

    async fn display_pin_code(&self, device: ObjectPath<'_>, pin_code: String) {
        if let Ok(passkey) = pin_code.parse::<u32>() {
            self.show(device, passkey).await;
        }
    }

    async fn request_passkey(&self, device: ObjectPath<'_>) -> u32 {
        let passkey = rand::random_range(0_u32..1_000_000);
        self.show(device, passkey).await;
        passkey
    }

    async fn display_passkey(&self, device: ObjectPath<'_>, passkey: u32, entered: u16) {
        let _ = entered;
        self.show(device, passkey).await;
    }

    async fn request_confirmation(&self, device: ObjectPath<'_>, passkey: u32) -> fdo::Result<()> {
        self.show(device, passkey).await;
        Ok(())
    }

    async fn request_authorization(&self, device: ObjectPath<'_>) -> fdo::Result<()> {
        self.finish().await;
        if let Err(error) = self.trust(device).await {
            tracing::warn!(%error, "Bluetooth device authorized but could not be marked trusted");
        }
        Ok(())
    }

    async fn authorize_service(&self, device: ObjectPath<'_>, uuid: String) -> fdo::Result<()> {
        let _ = uuid;
        self.finish().await;
        if let Err(error) = self.trust(device).await {
            tracing::warn!(%error, "Bluetooth service authorized but device could not be marked trusted");
        }
        Ok(())
    }

    async fn cancel(&self) {
        self.clear().await;
    }
}

async fn run(manager: BluetoothManager) {
    let initial = Duration::from_millis(manager.inner.config.reconnect_initial_milliseconds);
    let maximum = Duration::from_secs(manager.inner.config.reconnect_max_seconds);
    let mut backoff = initial;
    loop {
        let Some(coordinator) = manager.coordinator() else {
            return;
        };
        match register(&manager, coordinator.clone()).await {
            Ok(()) => backoff = initial,
            Err(error) => {
                let _ = coordinator
                    .send(Event::AdapterStatus {
                        subsystem: Subsystem::Bluetooth,
                        status: AdapterStatus::Unavailable(EffectError::unavailable(
                            error.to_string(),
                        )),
                    })
                    .await;
                tracing::warn!(%error, backoff_ms = backoff.as_millis(), "Bluetooth adapter unavailable; retrying");
                tokio::time::sleep(backoff).await;
                backoff = backoff.saturating_mul(2).min(maximum);
            }
        }
    }
}

async fn register(manager: &BluetoothManager, coordinator: CoordinatorHandle) -> zbus::Result<()> {
    let connection = Connection::system().await?;
    let agent = PairingAgent {
        connection: connection.clone(),
        coordinator: coordinator.clone(),
        current: Arc::new(Mutex::new(None)),
        display_duration: Duration::from_secs(manager.inner.config.passkey_display_seconds),
        manager: manager.clone(),
    };
    connection
        .object_server()
        .at(AGENT_PATH, agent.clone())
        .await?;
    let agent_manager = AgentManagerProxy::new(&connection).await?;
    let agent_path = ObjectPath::try_from(AGENT_PATH).expect("static agent path is valid");
    agent_manager
        .register_agent(agent_path.clone(), CAPABILITY)
        .await?;
    agent_manager
        .request_default_agent(agent_path.clone())
        .await?;
    let object_manager = zbus::fdo::ObjectManagerProxy::builder(&connection)
        .destination(BLUEZ_SERVICE)?
        .path("/")?
        .build()
        .await?;
    let adapter_path = selected_adapter_path(Path::new(ADAPTER_PATH_FILE));
    let adapter = AdapterProxy::builder(&connection)
        .path(adapter_path.clone())?
        .build()
        .await?;
    let _ = coordinator
        .send(Event::AdapterStatus {
            subsystem: Subsystem::Bluetooth,
            status: AdapterStatus::Available,
        })
        .await;
    tracing::info!(
        capability = CAPABILITY,
        adapter = %adapter_path,
        "Bluetooth pairing agent registered"
    );

    let mut leds = LedController::new(LED_ROOT);
    let mut applied_pairable = None;
    let mut applied_led = None;
    let mut keepalive = 0_u8;
    loop {
        let pairable = manager.pairing_open();
        if applied_pairable != Some(pairable) {
            match set_pairing_properties(&adapter, pairable).await {
                Ok(()) => applied_pairable = Some(pairable),
                Err(error) => {
                    tracing::debug!(%error, pairable, "Bluetooth adapter properties not ready");
                }
            }
        }

        let connected = connected_device_exists(&object_manager)
            .await
            .unwrap_or_else(|error| {
                tracing::debug!(%error, "could not inspect connected Bluetooth devices");
                false
            });
        if let Err(error) = agent.finish_if_paired().await {
            tracing::debug!(%error, "could not inspect active Bluetooth pairing");
        }
        let led = if pairable {
            LedState::Blinking
        } else if connected {
            LedState::Solid
        } else {
            LedState::Off
        };
        if applied_led != Some(led) {
            if let Err(error) = leds.apply(led) {
                tracing::warn!(%error, ?led, "could not update Bluetooth LED");
            } else {
                applied_led = Some(led);
            }
        }

        tokio::time::sleep(Duration::from_secs(1)).await;
        keepalive = keepalive.wrapping_add(1);
        if keepalive.is_multiple_of(5) {
            agent_manager
                .request_default_agent(agent_path.clone())
                .await?;
        }
    }
}

fn selected_adapter_path(path: &Path) -> OwnedObjectPath {
    adapter_path_from(std::fs::read_to_string(path).ok().as_deref())
}

fn adapter_path_from(contents: Option<&str>) -> OwnedObjectPath {
    contents
        .and_then(|value| OwnedObjectPath::try_from(value.trim().to_owned()).ok())
        .filter(is_adapter_path)
        .unwrap_or_else(|| {
            OwnedObjectPath::try_from(ADAPTER_PATH.to_owned())
                .expect("the fallback Bluetooth adapter path is valid")
        })
}

fn is_adapter_path(path: &OwnedObjectPath) -> bool {
    path.as_str()
        .strip_prefix("/org/bluez/hci")
        .is_some_and(|index| !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit()))
}

async fn set_pairing_properties(adapter: &AdapterProxy<'_>, enabled: bool) -> zbus::Result<()> {
    adapter.set_alias("libretouch").await?;
    adapter.set_pairable(enabled).await?;
    adapter.set_discoverable(enabled).await
}

async fn connected_device_exists(
    manager: &zbus::fdo::ObjectManagerProxy<'_>,
) -> zbus::Result<bool> {
    let objects = manager.get_managed_objects().await?;
    Ok(objects.values().any(|interfaces| {
        interfaces
            .iter()
            .find(|(interface, _)| interface.as_str() == DEVICE_INTERFACE)
            .and_then(|(_, properties)| properties.get("Connected"))
            .and_then(|value: &OwnedValue| value.try_clone().ok())
            .and_then(|value| bool::try_from(value).ok())
            .unwrap_or(false)
    }))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LedState {
    Off,
    Blinking,
    Solid,
}

#[derive(Debug)]
struct LedController {
    root: PathBuf,
    leds: Vec<PathBuf>,
}

impl LedController {
    fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            leds: Vec::new(),
        }
    }

    fn apply(&mut self, state: LedState) -> std::io::Result<()> {
        if self.leds.is_empty() {
            self.leds = discover_leds(&self.root)?;
            if self.leds.is_empty() {
                tracing::debug!(root = %self.root.display(), "device has no Bluetooth LED");
                return Ok(());
            }
            tracing::info!(leds = ?self.leds, "Bluetooth LEDs discovered");
        }
        for led in &self.leds {
            let maximum = std::fs::read_to_string(led.join("max_brightness"))?
                .trim()
                .parse::<u32>()
                .unwrap_or(1);
            match state {
                LedState::Off => {
                    std::fs::write(led.join("trigger"), "none")?;
                    std::fs::write(led.join("brightness"), "0")?;
                }
                LedState::Blinking => {
                    std::fs::write(led.join("trigger"), "timer")?;
                    std::fs::write(led.join("delay_on"), "500")?;
                    std::fs::write(led.join("delay_off"), "500")?;
                    std::fs::write(led.join("brightness"), maximum.to_string())?;
                }
                LedState::Solid => {
                    std::fs::write(led.join("trigger"), "none")?;
                    std::fs::write(led.join("brightness"), maximum.to_string())?;
                }
            }
        }
        Ok(())
    }
}

fn discover_leds(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut leds = std::fs::read_dir(root)?
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains("bluetooth")
        })
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    leds.sort();
    Ok(leds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_adapter_path_accepts_a_bluez_controller() {
        assert_eq!(
            adapter_path_from(Some("/org/bluez/hci1\n")).as_str(),
            "/org/bluez/hci1"
        );
    }

    #[test]
    fn selected_adapter_path_falls_back_for_missing_or_invalid_values() {
        for contents in [
            None,
            Some(""),
            Some("/org/bluez/hci"),
            Some("/org/bluez/device0"),
        ] {
            assert_eq!(adapter_path_from(contents).as_str(), ADAPTER_PATH);
        }
    }

    #[test]
    fn only_bluetooth_function_leds_blink_and_then_stay_solid() {
        let root =
            std::env::temp_dir().join(format!("libretouch-led-test-{}", rand::random::<u64>()));
        let bluetooth = root.join("blue:bluetooth-1");
        let wlan = root.join("white:wlan");
        for led in [&bluetooth, &wlan] {
            std::fs::create_dir_all(led).unwrap();
            for file in ["brightness", "trigger", "delay_on", "delay_off"] {
                std::fs::write(led.join(file), "0").unwrap();
            }
            std::fs::write(led.join("max_brightness"), "255").unwrap();
        }

        let mut controller = LedController::new(&root);
        controller.apply(LedState::Blinking).unwrap();
        assert_eq!(
            std::fs::read_to_string(bluetooth.join("trigger")).unwrap(),
            "timer"
        );
        assert_eq!(
            std::fs::read_to_string(bluetooth.join("delay_on")).unwrap(),
            "500"
        );
        assert_eq!(std::fs::read_to_string(wlan.join("trigger")).unwrap(), "0");

        controller.apply(LedState::Solid).unwrap();
        assert_eq!(
            std::fs::read_to_string(bluetooth.join("trigger")).unwrap(),
            "none"
        );
        assert_eq!(
            std::fs::read_to_string(bluetooth.join("brightness")).unwrap(),
            "255"
        );

        std::fs::remove_dir_all(root).unwrap();
    }
}
