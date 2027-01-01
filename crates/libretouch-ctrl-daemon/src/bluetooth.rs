//! BlueZ pairing policy and front-panel Bluetooth indication.
//!
//! Batahola owns Bluetooth audio. This adapter owns the appliance policy:
//! BlueZ is pairable and discoverable only during the physical-button window,
//! passkeys go through the serialized display state, and Bluetooth LEDs show
//! pairing (blink) or a connected phone (solid). It also disconnects phones when
//! the device goes to standby.
//!
//! With a controller that can do LE Audio it also announces the speaker over LE,
//! which a phone needs to find and to come back to it.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use libretouch_ctrl_core::{
    AdapterStatus, BluetoothDevice, EffectError, Event, OperationId, PairingCode, Subsystem,
};
use zbus::fdo;
use zbus::{Connection, interface};
use zbus::{ObjectPath, OwnedObjectPath, OwnedVariant};

use crate::config::BluetoothConfig;
use crate::coordinator::CoordinatorHandle;

const ADVERTISEMENT_PATH: &str = "/org/libretouch/BluetoothAdvertisement";
const AGENT_PATH: &str = "/org/libretouch/BluetoothAgent";
/// The Audio Stream Control Service. `BlueZ` lists it among the adapter's UUIDs
/// once there is an LE Audio endpoint, which takes a controller that can do it.
const ASCS_UUID: &str = "0000184e-0000-1000-8000-00805f9b34fb";
/// The Common Audio Service.
const CAS_UUID: &str = "00001853-0000-1000-8000-00805f9b34fb";
/// The announcement of the Audio Stream Control Service, from the Basic Audio
/// Profile: a general one, available for every context as a sink and none as a
/// source, without metadata. A targeted one would ask phones to connect by
/// themselves, also in standby.
const ASCS_ANNOUNCEMENT: [u8; 6] = [0x00, 0xff, 0x0f, 0x00, 0x00, 0x00];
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
    #[zbus(property, name = "UUIDs")]
    fn uuids(&self) -> zbus::Result<Vec<String>>;
    #[zbus(property)]
    fn set_alias(&self, alias: &str) -> zbus::Result<()>;
    #[zbus(property)]
    fn set_discoverable(&self, discoverable: bool) -> zbus::Result<()>;
    #[zbus(property)]
    fn set_pairable(&self, pairable: bool) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.bluez.LEAdvertisingManager1",
    default_service = "org.bluez"
)]
trait AdvertisingManager {
    fn register_advertisement(
        &self,
        advertisement: ObjectPath<'_>,
        options: HashMap<&str, zbus::Variant<'_>>,
    ) -> zbus::Result<()>;
    fn unregister_advertisement(&self, advertisement: ObjectPath<'_>) -> zbus::Result<()>;
}

#[zbus::proxy(interface = "org.bluez.Device1", default_service = "org.bluez")]
trait Device {
    #[zbus(property)]
    fn set_trusted(&self, trusted: bool) -> zbus::Result<()>;
    fn disconnect(&self) -> zbus::Result<()>;
}

/// The adapter's alias until a device name is set.
const DEFAULT_ALIAS: &str = "libretouch";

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
    /// Whether the adapter has been there once.
    ready: tokio::sync::watch::Sender<bool>,
    /// The alias the adapter should carry: the device name.
    alias: Mutex<Option<String>>,
    /// A confirmation is pending: the LED blinks as for pairing.
    confirming: AtomicBool,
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
                ready: tokio::sync::watch::Sender::new(false),
                alias: Mutex::new(None),
                confirming: AtomicBool::new(false),
            }),
        }
    }

    /// Wait until the adapter is there for the first time.
    pub fn ready(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut ready = self.inner.ready.subscribe();
        async move {
            let _ = ready.wait_for(|ready| *ready).await;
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

    /// Use `name` as the adapter's alias from now on.
    pub fn set_alias(&self, name: String) {
        *self
            .inner
            .alias
            .lock()
            .expect("Bluetooth alias lock poisoned") = Some(name);
    }

    /// Blink the LED while a confirmation is pending.
    pub fn set_confirming(&self, confirming: bool) {
        self.inner.confirming.store(confirming, Ordering::Release);
    }

    /// The device name, or "libretouch" until one is set.
    fn wanted_alias(&self) -> String {
        self.inner
            .alias
            .lock()
            .expect("Bluetooth alias lock poisoned")
            .clone()
            .unwrap_or_else(|| DEFAULT_ALIAS.to_owned())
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
}

impl PairingAgent {
    async fn show(&self, _device: ObjectPath<'_>, passkey: u32) {
        let operation = OperationId(NEXT_OPERATION.fetch_add(1, Ordering::Relaxed));
        *self
            .current
            .lock()
            .expect("Bluetooth pairing display lock poisoned") =
            Some(DisplayedPairing { operation });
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

    async fn finish(&self) {
        // Close the window first so clearing the PIN cannot briefly reveal the
        // ready screen again after a successful authorization.
        self.manager.close_current_pairing().await;
        self.clear().await;
    }

    async fn trust(&self, device: ObjectPath<'_>) -> fdo::Result<()> {
        let proxy = DeviceProxy::builder(&self.connection)
            .path(device)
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

/// What the speaker announces over LE. `BlueZ` reads it when it is registered.
#[derive(Clone, Debug)]
struct Advertisement {
    /// Whether phones should show the speaker to pair with.
    discoverable: Arc<AtomicBool>,
}

#[allow(clippy::unused_self)]
#[interface(name = "org.bluez.LEAdvertisement1")]
impl Advertisement {
    #[zbus(property, name = "Type")]
    fn kind(&self) -> String {
        "peripheral".to_owned()
    }

    #[zbus(property, name = "ServiceUUIDs")]
    fn service_uuids(&self) -> Vec<String> {
        vec![ASCS_UUID.to_owned(), CAS_UUID.to_owned()]
    }

    #[zbus(property)]
    fn service_data(&self) -> HashMap<String, OwnedVariant> {
        let announcement = OwnedVariant::try_from(zbus::Variant::from(ASCS_ANNOUNCEMENT.to_vec()))
            .expect("bytes hold no file descriptor");
        HashMap::from([(ASCS_UUID.to_owned(), announcement)])
    }

    #[zbus(property)]
    fn discoverable(&self) -> bool {
        self.discoverable.load(Ordering::Acquire)
    }

    #[zbus(property)]
    fn includes(&self) -> Vec<String> {
        // A paired phone knows the name.
        if self.discoverable() {
            vec!["local-name".to_owned()]
        } else {
            Vec::new()
        }
    }

    /// Called when `BlueZ` drops the advertisement by itself.
    fn release(&self) {}
}

/// Keeps the announcement as it should be.
struct Advertiser {
    manager: AdvertisingManagerProxy<'static>,
    discoverable: Arc<AtomicBool>,
    /// What the current announcement was made for, if there is one.
    applied: Option<Announced>,
}

/// An announcement is made anew when one of these changes: it ends with a
/// connection, and the kernel was seen not to take it up again by itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Announced {
    discoverable: bool,
    connected: bool,
}

impl Advertiser {
    async fn new(connection: &Connection, adapter: &OwnedObjectPath) -> zbus::Result<Self> {
        let discoverable = Arc::new(AtomicBool::new(false));
        connection
            .object_server()
            .at(
                ADVERTISEMENT_PATH,
                Advertisement {
                    discoverable: Arc::clone(&discoverable),
                },
            )
            .await?;
        Ok(Self {
            manager: AdvertisingManagerProxy::builder(connection)
                .path(adapter.clone())
                .build()
                .await?,
            discoverable,
            applied: None,
        })
    }

    fn path() -> ObjectPath<'static> {
        ObjectPath::try_from(ADVERTISEMENT_PATH).expect("static advertisement path is valid")
    }

    async fn stop(&mut self) {
        if self.applied.take().is_some()
            && let Err(error) = self.manager.unregister_advertisement(Self::path()).await
        {
            tracing::debug!(%error, "LE announcement was already gone");
        }
    }

    /// Announce what fits the state of the adapter.
    async fn follow(&mut self, adapter: &AdapterProxy<'_>, discoverable: bool, connected: bool) {
        let le_audio = adapter
            .uuids()
            .await
            .is_ok_and(|uuids| announces_le_audio(&uuids));
        self.apply(le_audio.then_some(Announced {
            discoverable,
            connected,
        }))
        .await;
    }

    /// Announce as `wanted`, or not at all.
    async fn apply(&mut self, wanted: Option<Announced>) {
        if self.applied == wanted {
            return;
        }
        self.stop().await;
        let Some(wanted) = wanted else { return };
        self.discoverable
            .store(wanted.discoverable, Ordering::Release);
        match self
            .manager
            .register_advertisement(Self::path(), HashMap::new())
            .await
        {
            Ok(()) => {
                tracing::debug!(?wanted, "announcing LE Audio");
                self.applied = Some(wanted);
            }
            Err(error) => tracing::debug!(%error, "LE announcement not possible yet"),
        }
    }
}

fn announces_le_audio(uuids: &[String]) -> bool {
    uuids
        .iter()
        .any(|uuid| uuid.eq_ignore_ascii_case(ASCS_UUID))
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

async fn register_agent(
    connection: &Connection,
    agent: &PairingAgent,
    path: &ObjectPath<'_>,
) -> zbus::Result<AgentManagerProxy<'static>> {
    connection
        .object_server()
        .at(AGENT_PATH, agent.clone())
        .await?;
    let agent_manager = AgentManagerProxy::new(connection).await?;
    agent_manager
        .register_agent(path.clone(), CAPABILITY)
        .await?;
    agent_manager.request_default_agent(path.clone()).await?;
    Ok(agent_manager)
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
    let agent_path = ObjectPath::try_from(AGENT_PATH).expect("static agent path is valid");
    let agent_manager = register_agent(&connection, &agent, &agent_path).await?;
    let object_manager = zbus::fdo::ObjectManagerProxy::builder(&connection)
        .destination(BLUEZ_SERVICE)
        .path("/")
        .build()
        .await?;
    // Seed the connected set once, then follow it by signal. See
    // `KnownDevices` for why this is not a poll.
    let adapter_path = selected_adapter_path(Path::new(ADAPTER_PATH_FILE));
    let connected_devices = seed_connected(&object_manager, &adapter_path).await;
    tokio::spawn(watch_connected(
        connection.clone(),
        Arc::clone(&connected_devices),
        coordinator.clone(),
    ));

    let adapter = AdapterProxy::builder(&connection)
        .path(adapter_path.clone())
        .build()
        .await?;
    let mut advertiser = Advertiser::new(&connection, &adapter_path).await?;
    let _ = coordinator
        .send(Event::AdapterStatus {
            subsystem: Subsystem::Bluetooth,
            status: AdapterStatus::Available,
        })
        .await;
    manager.inner.ready.send_replace(true);
    tracing::info!(
        capability = CAPABILITY,
        adapter = %adapter_path,
        "Bluetooth pairing agent registered"
    );

    let mut leds = LedController::new(LED_ROOT);
    let mut applied_pairable = None;
    let mut applied_alias: Option<String> = None;
    let mut applied_led = None;
    let mut keepalive = 0_u8;
    let mut paired = None;
    loop {
        // Over LE, no service is authorized after pairing, which closes the
        // window otherwise.
        let now_paired = connected_devices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .paired()
            .len();
        if paired
            .replace(now_paired)
            .is_some_and(|before| now_paired > before)
        {
            agent.finish().await;
        }

        let pairable = manager.pairing_open();
        if applied_pairable != Some(pairable) {
            // The kernel refuses to change it at times while announcing.
            advertiser.stop().await;
            match set_pairing_properties(&adapter, pairable).await {
                Ok(()) => applied_pairable = Some(pairable),
                Err(error) => {
                    tracing::debug!(%error, pairable, "Bluetooth adapter properties not ready");
                }
            }
        }

        let alias = manager.wanted_alias();
        if applied_alias.as_ref() != Some(&alias) {
            match adapter.set_alias(&alias).await {
                Ok(()) => applied_alias = Some(alias),
                Err(error) => tracing::debug!(%error, "Bluetooth alias not set yet"),
            }
        }

        let connected = connected_devices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .any();
        advertiser.follow(&adapter, pairable, connected).await;

        let confirming = manager.inner.confirming.load(Ordering::Acquire);
        let led = LedState::new(pairable || confirming, connected);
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

/// Disconnect the devices at `addresses`. They stay paired and may come back.
pub async fn disconnect(addresses: Vec<String>) {
    let adapter = selected_adapter_path(Path::new(ADAPTER_PATH_FILE));
    let connection = match Connection::system().await {
        Ok(connection) => connection,
        Err(error) => {
            tracing::warn!(%error, "could not disconnect Bluetooth devices");
            return;
        }
    };
    for address in addresses {
        let result = async {
            DeviceProxy::builder(&connection)
                .path(device_path(&adapter, &address))
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await?
                .disconnect()
                .await
        }
        .await;
        match result {
            Ok(()) => tracing::info!("Bluetooth device disconnected for standby"),
            Err(error) => tracing::warn!(%error, "could not disconnect a Bluetooth device"),
        }
    }
}

fn device_path(adapter: &OwnedObjectPath, address: &str) -> String {
    format!("{}/dev_{}", adapter.as_str(), address.replace(':', "_"))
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
    adapter.set_pairable(enabled).await?;
    adapter.set_discoverable(enabled).await
}

/// One `GetManagedObjects` at startup, to know what is already connected
/// before any signal arrives.
async fn seed_connected(
    object_manager: &zbus::fdo::ObjectManagerProxy<'_>,
    adapter: &OwnedObjectPath,
) -> Arc<Mutex<KnownDevices>> {
    let connected = Arc::new(Mutex::new(KnownDevices::new(adapter)));
    match object_manager.get_managed_objects().await {
        Ok(objects) => {
            let mut devices = connected
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (path, interfaces) in &objects {
                let interfaces = interfaces
                    .iter()
                    .map(|(name, properties)| (name.as_str().to_owned(), properties.clone()))
                    .collect();
                devices.add_object(path.as_str(), &interfaces);
            }
        }
        Err(error) => tracing::warn!(%error, "could not seed connected Bluetooth devices"),
    }
    connected
}

/// Follow BlueZ's device set until the connection drops.
///
/// Three signals matter: a device object arriving or leaving, and `Connected`
/// flipping on one that is already known. Anything else BlueZ emits — and it
/// emits a great deal while scanning — is ignored without a round trip.
async fn watch_connected(
    connection: Connection,
    devices: Arc<Mutex<KnownDevices>>,
    coordinator: CoordinatorHandle,
) {
    if let Err(error) = watch_connected_inner(&connection, &devices, &coordinator).await {
        tracing::warn!(%error, "Bluetooth device watch ended; LED may go stale");
    }
}

async fn watch_connected_inner(
    connection: &Connection,
    devices: &Arc<Mutex<KnownDevices>>,
    coordinator: &CoordinatorHandle,
) -> zbus::Result<()> {
    let object_manager = zbus::fdo::ObjectManagerProxy::builder(connection)
        .destination(BLUEZ_SERVICE)
        .path("/")
        .build()
        .await?;
    let mut added = object_manager.receive_interfaces_added().await?;
    let mut removed = object_manager.receive_interfaces_removed().await?;

    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(BLUEZ_SERVICE)
        .interface("org.freedesktop.DBus.Properties")
        .member("PropertiesChanged")
        // Only Device1 deltas; the transport's Volume changes several times a
        // second while a volume key is held and has nothing to say about this.
        .add_arg(DEVICE_INTERFACE)
        .build()?;
    let mut properties = zbus::MessageStream::for_match_rule(rule, connection, None).await?;

    let mut reported = None;
    loop {
        let paired = devices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .paired();
        if reported.as_ref() != Some(&paired) {
            let _ = coordinator
                .send(Event::BluetoothDevices(paired.clone()))
                .await;
            reported = Some(paired);
        }
        tokio::select! {
            signal = added.next() => {
                let Some(signal) = signal else { return Ok(()) };
                let args = signal.args()?;
                devices
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .add_object(args.object_path().as_str(), &to_owned_interfaces(args.interfaces_and_properties()));
            }
            signal = removed.next() => {
                let Some(signal) = signal else { return Ok(()) };
                let args = signal.args()?;
                let interfaces: Vec<String> =
                    args.interfaces().iter().map(|name| name.as_str().to_owned()).collect();
                devices
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove_object(args.object_path().as_str(), &interfaces);
            }
            message = properties.next() => {
                let Some(Ok(message)) = message else { return Ok(()) };
                let Some(path) = message.header().path().map(|p| p.as_str().to_owned()) else {
                    continue;
                };
                let Ok((_interface, changed, _invalidated)) = message
                    .body()
                    .deserialize::<(String, HashMap<String, OwnedVariant>, Vec<String>)>()
                else {
                    continue;
                };
                devices
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .apply_properties(&path, &changed);
            }
        }
    }
}

/// Borrowed `InterfacesAdded` payload to the owned shape `KnownDevices`
/// folds over.
fn to_owned_interfaces(
    interfaces: &HashMap<zbus::names::InterfaceName<'_>, HashMap<&str, zbus::Variant<'_>>>,
) -> HashMap<String, HashMap<String, OwnedVariant>> {
    interfaces
        .iter()
        .map(|(name, properties)| {
            let properties = properties
                .iter()
                .filter_map(|(key, value)| {
                    Some((
                        (*key).to_owned(),
                        OwnedVariant::try_from(value.try_clone().ok()?).ok()?,
                    ))
                })
                .collect();
            (name.as_str().to_owned(), properties)
        })
        .collect()
}

/// The devices BlueZ knows, maintained from signals.
///
/// Asking BlueZ means `GetManagedObjects`, which walks its entire object tree.
/// Doing that on a timer put a steady load on bluetoothd, which is
/// single-threaded and is also servicing the A2DP stream this device is
/// playing. So the set is seeded once and then followed by signal.
///
/// Kept as plain paths over plain maps so the folding logic is testable
/// without a bus.
#[derive(Debug, Default)]
struct KnownDevices {
    /// The object path of the adapter in use. With a second one, such as the
    /// onboard radio next to a stick, a phone can be paired with both.
    adapter: String,
    devices: HashMap<String, KnownDevice>,
}

#[derive(Debug, Default)]
struct KnownDevice {
    address: String,
    name: String,
    paired: bool,
    connected: bool,
}

fn property<T: TryFrom<OwnedVariant>>(
    properties: &HashMap<String, OwnedVariant>,
    name: &str,
) -> Option<T> {
    T::try_from(properties.get(name)?.try_clone().ok()?).ok()
}

impl KnownDevices {
    fn new(adapter: &OwnedObjectPath) -> Self {
        Self {
            adapter: adapter.as_str().into(),
            devices: HashMap::new(),
        }
    }

    fn is_ours(&self, path: &str) -> bool {
        path.strip_prefix(&self.adapter)
            .is_some_and(|rest| rest.starts_with('/'))
    }

    /// Whether any device is connected, for the LED.
    fn any(&self) -> bool {
        self.devices.values().any(|device| device.connected)
    }

    /// The paired devices, in an order that does not change by itself.
    fn paired(&self) -> Vec<BluetoothDevice> {
        let mut paired: Vec<_> = self
            .devices
            .values()
            .filter(|device| device.paired && !device.address.is_empty())
            .map(|device| BluetoothDevice {
                address: device.address.clone(),
                name: device.name.clone(),
                connected: device.connected,
            })
            .collect();
        paired.sort_by(|a, b| (&a.name, &a.address).cmp(&(&b.name, &b.address)));
        paired
    }

    /// Fold in one object's interfaces, as delivered by `GetManagedObjects`
    /// or `InterfacesAdded`.
    fn add_object(
        &mut self,
        path: &str,
        interfaces: &HashMap<String, HashMap<String, OwnedVariant>>,
    ) {
        if let Some(properties) = interfaces.get(DEVICE_INTERFACE) {
            self.devices.remove(path);
            self.apply_properties(path, properties);
        }
    }

    /// Fold in a `PropertiesChanged` delta for `Device1`.
    ///
    /// What a delta does not mention stays as it is: BlueZ emits these
    /// constantly for RSSI and friends while scanning, and treating an absent
    /// `Connected` as `false` would drop a connected phone and turn the LED
    /// off underneath it.
    fn apply_properties(&mut self, path: &str, changed: &HashMap<String, OwnedVariant>) {
        if !self.is_ours(path) {
            return;
        }
        let device = self.devices.entry(path.to_owned()).or_default();
        if let Some(address) = property(changed, "Address") {
            device.address = address;
        }
        if let Some(name) = property(changed, "Alias") {
            device.name = name;
        }
        if let Some(paired) = property(changed, "Paired") {
            device.paired = paired;
        }
        if let Some(connected) = property(changed, "Connected") {
            device.connected = connected;
        }
    }

    fn remove_object(&mut self, path: &str, interfaces: &[String]) {
        if interfaces.iter().any(|name| name == DEVICE_INTERFACE) {
            self.devices.remove(path);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LedState {
    Off,
    Blinking,
    Solid,
}

impl LedState {
    fn new(waiting: bool, connected: bool) -> Self {
        if waiting {
            Self::Blinking
        } else if connected {
            Self::Solid
        } else {
            Self::Off
        }
    }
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

    fn value(v: impl Into<zbus::Variant<'static>>) -> OwnedVariant {
        OwnedVariant::try_from(v.into()).unwrap()
    }

    fn device(connected: bool) -> HashMap<String, HashMap<String, OwnedVariant>> {
        let mut properties = HashMap::new();
        properties.insert("Connected".to_owned(), value(connected));
        properties.insert("Address".to_owned(), value("AA:BB:CC:DD:EE:FF"));
        let mut interfaces = HashMap::new();
        interfaces.insert(DEVICE_INTERFACE.to_owned(), properties);
        interfaces
    }

    #[test]
    fn a_connected_device_is_tracked_and_a_disconnected_one_is_not() {
        let mut devices = KnownDevices::new(&adapter_path_from(None));
        devices.add_object("/org/bluez/hci0/dev_AA", &device(true));
        assert!(devices.any());

        devices.add_object("/org/bluez/hci0/dev_BB", &device(false));
        assert!(devices.any(), "the first device is still connected");

        devices.add_object("/org/bluez/hci0/dev_AA", &device(false));
        assert!(!devices.any());
    }

    #[test]
    fn connecting_and_disconnecting_by_property_delta_is_followed() {
        let mut devices = KnownDevices::new(&adapter_path_from(None));
        let path = "/org/bluez/hci0/dev_AA";

        let mut delta = HashMap::new();
        delta.insert("Connected".to_owned(), value(true));
        devices.apply_properties(path, &delta);
        assert!(devices.any());

        let mut delta = HashMap::new();
        delta.insert("Connected".to_owned(), value(false));
        devices.apply_properties(path, &delta);
        assert!(!devices.any());
    }

    #[test]
    fn a_delta_without_connected_leaves_the_set_alone() {
        // BlueZ emits these constantly while scanning. Treating an absent
        // key as false would drop a connected phone and blank the LED
        // underneath it.
        let mut devices = KnownDevices::new(&adapter_path_from(None));
        let path = "/org/bluez/hci0/dev_AA";
        devices.add_object(path, &device(true));

        let mut delta = HashMap::new();
        delta.insert("RSSI".to_owned(), value(-60_i16));
        devices.apply_properties(path, &delta);

        assert!(
            devices.any(),
            "an unrelated property must not disconnect it"
        );
    }

    #[test]
    fn removing_the_device_interface_drops_it() {
        let mut devices = KnownDevices::new(&adapter_path_from(None));
        let path = "/org/bluez/hci0/dev_AA";
        devices.add_object(path, &device(true));

        devices.remove_object(path, &["org.bluez.MediaTransport1".to_owned()]);
        assert!(
            devices.any(),
            "losing an unrelated interface is not a disconnect"
        );

        devices.remove_object(path, &[DEVICE_INTERFACE.to_owned()]);
        assert!(!devices.any());
    }

    #[test]
    fn an_object_without_a_device_interface_is_ignored() {
        let mut devices = KnownDevices::new(&adapter_path_from(None));
        let mut interfaces = HashMap::new();
        interfaces.insert("org.bluez.Adapter1".to_owned(), HashMap::new());
        devices.add_object("/org/bluez/hci0", &interfaces);
        assert!(!devices.any());
    }

    #[test]
    fn the_same_device_arriving_twice_is_counted_once() {
        let mut devices = KnownDevices::new(&adapter_path_from(None));
        let path = "/org/bluez/hci0/dev_AA";
        devices.add_object(path, &device(true));
        devices.add_object(path, &device(true));
        devices.add_object(path, &device(false));
        assert!(!devices.any());
    }

    #[test]
    fn only_paired_devices_are_listed_and_followed_by_delta() {
        let mut devices = KnownDevices::new(&adapter_path_from(None));
        let path = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF";
        devices.add_object(path, &device(true));
        assert!(devices.paired().is_empty(), "seen, but not paired");

        let delta = HashMap::from([
            ("Paired".to_owned(), value(true)),
            ("Alias".to_owned(), value("Phone")),
        ]);
        devices.apply_properties(path, &delta);
        let phone = BluetoothDevice {
            address: "AA:BB:CC:DD:EE:FF".into(),
            name: "Phone".into(),
            connected: true,
        };
        let adapter = adapter_path_from(None);
        assert_eq!(device_path(&adapter, &phone.address), path);
        assert_eq!(devices.paired(), [phone]);

        // Also paired with the radio that is not in use, which then does not
        // count: not twice in the list, and not as connected.
        let other = path.replace("hci0", "hci1");
        devices.add_object(&other, &device(true));
        devices.apply_properties(&other, &delta);
        assert_eq!(devices.paired().len(), 1);
        devices.remove_object(path, &[DEVICE_INTERFACE.to_owned()]);
        assert!(!devices.any());
    }

    #[test]
    fn le_audio_is_announced_only_with_its_service() {
        let uuid = |short: &str| format!("0000{short}-0000-1000-8000-00805F9B34FB");
        assert!(announces_le_audio(&[uuid("110b"), uuid("184E")]));
        assert!(!announces_le_audio(&[uuid("110b"), uuid("1800")]));
    }

    #[test]
    fn the_name_is_announced_only_while_pairing() {
        let advertisement = Advertisement {
            discoverable: Arc::new(AtomicBool::new(false)),
        };
        assert!(advertisement.includes().is_empty());
        advertisement.discoverable.store(true, Ordering::Release);
        assert_eq!(advertisement.includes(), ["local-name"]);
    }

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
