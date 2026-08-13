//! BlueZ pairing agent owned by the appliance control daemon.
//!
//! Pairing is user interface, not audio transport: Batahola still owns the
//! Bluetooth source and PipeWire graph, while this adapter supplies the
//! passkey shown on the product display and authorizes the paired phone.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use libretouch_ctrl_core::{
    AdapterStatus, EffectError, Event, OperationId, PairingCode, Subsystem,
};
use zbus::fdo;
use zbus::zvariant::ObjectPath;
use zbus::{Connection, interface};

use crate::config::BluetoothConfig;
use crate::coordinator::CoordinatorHandle;

const AGENT_PATH: &str = "/org/libretouch/BluetoothAgent";
const CAPABILITY: &str = "DisplayYesNo";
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

#[zbus::proxy(interface = "org.bluez.Device1", default_service = "org.bluez")]
trait Device {
    #[zbus(property)]
    fn set_trusted(&self, trusted: bool) -> zbus::Result<()>;
}

#[derive(Clone, Debug)]
struct PairingAgent {
    connection: Connection,
    coordinator: CoordinatorHandle,
    current: Arc<AtomicU64>,
    display_duration: Duration,
}

impl PairingAgent {
    async fn show(&self, passkey: u32) {
        let operation = OperationId(NEXT_OPERATION.fetch_add(1, Ordering::Relaxed));
        self.current.store(operation.0, Ordering::Release);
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
            if current
                .compare_exchange(operation.0, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                let _ = coordinator
                    .send(Event::BluetoothPairingClosed { operation })
                    .await;
            }
        });
    }

    async fn clear(&self) {
        let operation = OperationId(self.current.swap(0, Ordering::AcqRel));
        if operation.0 != 0 {
            let _ = self
                .coordinator
                .send(Event::BluetoothPairingClosed { operation })
                .await;
        }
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
        let _ = device;
        let passkey = rand::random_range(0_u32..1_000_000);
        self.show(passkey).await;
        format!("{passkey:06}")
    }

    async fn display_pin_code(&self, device: ObjectPath<'_>, pin_code: String) {
        let _ = device;
        if let Ok(passkey) = pin_code.parse::<u32>() {
            self.show(passkey).await;
        }
    }

    async fn request_passkey(&self, device: ObjectPath<'_>) -> u32 {
        let _ = device;
        let passkey = rand::random_range(0_u32..1_000_000);
        self.show(passkey).await;
        passkey
    }

    async fn display_passkey(&self, device: ObjectPath<'_>, passkey: u32, entered: u16) {
        let _ = (device, entered);
        self.show(passkey).await;
    }

    async fn request_confirmation(&self, device: ObjectPath<'_>, passkey: u32) -> fdo::Result<()> {
        self.show(passkey).await;
        let _ = device;
        Ok(())
    }

    async fn request_authorization(&self, device: ObjectPath<'_>) -> fdo::Result<()> {
        if let Err(error) = self.trust(device).await {
            tracing::warn!(%error, "Bluetooth device authorized but could not be marked trusted");
        }
        Ok(())
    }

    async fn authorize_service(&self, device: ObjectPath<'_>, uuid: String) -> fdo::Result<()> {
        let _ = uuid;
        if let Err(error) = self.trust(device).await {
            tracing::warn!(%error, "Bluetooth service authorized but device could not be marked trusted");
        }
        Ok(())
    }

    async fn cancel(&self) {
        self.clear().await;
    }
}

pub fn spawn(
    config: BluetoothConfig,
    coordinator: CoordinatorHandle,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let initial = Duration::from_millis(config.reconnect_initial_milliseconds);
        let maximum = Duration::from_secs(config.reconnect_max_seconds);
        let mut backoff = initial;
        loop {
            match register(&config, coordinator.clone()).await {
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
                    tracing::warn!(%error, backoff_ms = backoff.as_millis(), "Bluetooth agent unavailable; retrying");
                    tokio::time::sleep(backoff).await;
                    backoff = backoff.saturating_mul(2).min(maximum);
                }
            }
        }
    })
}

async fn register(config: &BluetoothConfig, coordinator: CoordinatorHandle) -> zbus::Result<()> {
    let connection = Connection::system().await?;
    let agent = PairingAgent {
        connection: connection.clone(),
        coordinator: coordinator.clone(),
        current: Arc::new(AtomicU64::new(0)),
        display_duration: Duration::from_secs(config.passkey_display_seconds),
    };
    connection.object_server().at(AGENT_PATH, agent).await?;
    let manager = AgentManagerProxy::new(&connection).await?;
    let path = ObjectPath::try_from(AGENT_PATH).expect("static agent path is valid");
    manager.register_agent(path.clone(), CAPABILITY).await?;
    manager.request_default_agent(path.clone()).await?;
    let _ = coordinator
        .send(Event::AdapterStatus {
            subsystem: Subsystem::Bluetooth,
            status: AdapterStatus::Available,
        })
        .await;
    tracing::info!(
        capability = CAPABILITY,
        "Bluetooth pairing agent registered"
    );

    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        manager.request_default_agent(path.clone()).await?;
    }
}
