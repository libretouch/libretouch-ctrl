#![deny(unsafe_code)]

mod amplifier;
mod batahola;
mod batahola_bus;
mod bluetooth;
mod config;
mod control_bus;
mod coordinator;
mod display;
mod displayd;
mod hostname;
mod input;
mod night;
mod persistence;
mod ports;
mod wifi;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use amplifier::GpiodAmplifier;
use anyhow::{Context, Result};
use batahola::{BataholaPort, CoordinatorBridge, ZbusBatahola};
use config::Config;
use coordinator::CoordinatorHandle;
use libretouch_ctrl_core::{AdapterStatus, EffectError, Event, OperatingMode, Subsystem};
use ports::Ports;
use tracing_subscriber::EnvFilter;

const DEFAULT_CONFIG: &str = "/etc/libretouch-ctrl/libretouch-ctrl.toml";

#[tokio::main(flavor = "current_thread")]
#[allow(clippy::too_many_lines)] // Startup keeps adapter ownership and degraded reporting visible.
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .try_init()
        .map_err(|error| anyhow::anyhow!("initialize tracing: {error}"))?;

    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let config_path = config_path(arguments.into_iter())?;
    let config = Config::load(&config_path)?;
    if config.legacy_api.is_some() {
        tracing::warn!(
            "ignoring [api]: the HTTPS API is served by libretouch-http now; remove the table"
        );
    }
    tracing::info!(
        path = %config_path.display(),
        input_enabled = config.input.enabled,
        amplifier_enabled = config.amplifier.enabled,
        amplifier_active_high = config.amplifier.standby_active_high,
        display_enabled = config.display.enabled,
        "configuration loaded"
    );

    let mut batahola = ZbusBatahola::spawn(&config.batahola_runtime());
    let mut batahola_events = batahola.take_events();
    let batahola = Arc::new(batahola);
    let amplifier = config
        .amplifier
        .enabled
        .then(|| Arc::new(GpiodAmplifier::new(config.amplifier.clone())) as Arc<_>);
    let (display_queue, display_receiver) = display::DisplayQueue::new();
    let (persistence, loaded) =
        persistence::PersistenceHandle::start(config.persistence.data_dir.clone());
    let bluetooth = config
        .bluetooth
        .enabled
        .then(|| bluetooth::BluetoothManager::new(config.bluetooth.clone()));
    let (wifi, wifi_task) = if config.wifi.enabled {
        let (handle, task) = wifi::spawn(config.wifi.clone());
        (handle, Some(task))
    } else {
        (wifi::WifiHandle::disabled(), None)
    };
    let (confirmations, _) = tokio::sync::broadcast::channel(16);
    let (coordinator, task) = coordinator::spawn(
        128,
        config.policy(),
        Arc::new(Ports {
            batahola: batahola.clone(),
            amplifier,
            display: config.display.enabled.then_some(display_queue.clone()),
            persistence: persistence.clone(),
            bluetooth: bluetooth.clone(),
            wifi: wifi.clone(),
            confirmations: confirmations.clone(),
        }),
    );
    if let Some(bluetooth) = &bluetooth {
        bluetooth.attach_coordinator(coordinator.clone());
    }
    if let Some(task) = wifi_task {
        task.start(coordinator.clone());
    }
    persistence.attach_coordinator(coordinator.clone());
    if config.control.enabled {
        let control = config.control.clone();
        let control_coordinator = coordinator.clone();
        let receiver = confirmations.subscribe();
        let standby_after = config.policy().idle_timeout;
        tokio::spawn(async move {
            let connection = match (&control.address, control.bus.as_str()) {
                (Some(address), _) => {
                    zbus::connection::Builder::address(address.as_str())
                        .build()
                        .await
                }
                (None, "session") => zbus::Connection::session().await,
                (None, _) => zbus::Connection::system().await,
            };
            let result = match connection {
                Ok(connection) => {
                    control_bus::serve(
                        connection,
                        control_coordinator,
                        control_bus::DeviceInfo::read(),
                        standby_after,
                        wifi,
                        receiver,
                    )
                    .await
                }
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                tracing::error!(%error, "org.libretouch.Control1 is not available");
            }
        });
    }
    let bridge_coordinator = coordinator.clone();
    tokio::spawn(async move {
        let mut bridge = CoordinatorBridge::default();
        while let Some(event) = batahola_events.recv().await {
            for event in bridge.map(event) {
                if bridge_coordinator.send(event).await.is_err() {
                    return;
                }
            }
        }
    });
    let mut startup_state = coordinator.subscribe();
    for event in required_startup_events() {
        coordinator.send(event).await?;
    }
    match loaded {
        Ok(document) => {
            coordinator
                .send_acknowledged(Event::PersistentLoaded(Box::new(
                    libretouch_ctrl_core::PersistentState {
                        presets: document.presets,
                        device_name: document.device_name,
                        standby_after: document.standby_after,
                        night: document.night,
                        bluetooth_stays: document.bluetooth_stays,
                    },
                )))
                .await?;
            coordinator
                .send_acknowledged(Event::AdapterStatus {
                    subsystem: Subsystem::Persistence,
                    status: AdapterStatus::Available,
                })
                .await?;
        }
        Err(error) => {
            coordinator
                .send_acknowledged(Event::AdapterStatus {
                    subsystem: Subsystem::Persistence,
                    status: AdapterStatus::Unavailable(EffectError {
                        code: "load_failed".into(),
                        detail: error.to_string(),
                    }),
                })
                .await?;
        }
    }
    night::spawn(coordinator.clone());
    if config.input.enabled {
        // The mapped key count is the quickest way to spot a config that
        // parsed but bound nothing -- an empty map reads as dead buttons.
        tracing::info!(
            devices = config.input.devices.len(),
            keys_mapped = config.input.key_map.len(),
            long_press_mapped = config.input.long_press_map.len(),
            chords = config.input.chords.len(),
            chord_threshold_ms = config.input.chord_threshold_milliseconds,
            "input enabled"
        );
        input::spawn(config.input.clone(), coordinator.clone());
    } else {
        tracing::warn!("input is disabled in config; no button will do anything");
    }
    if config.amplifier.enabled {
        tracing::info!(
            standby_line = ?config.amplifier.standby_line,
            fault_line = ?config.amplifier.fault_line,
            "amplifier enabled"
        );
        amplifier::spawn_monitor(config.amplifier.clone(), coordinator.clone());
    }
    if config.display.enabled {
        display_queue.enqueue(coordinator.subscribe().borrow().clone());
        // Bluetooth is the last thing to start.
        let bluetooth_ready = bluetooth.as_ref().map(bluetooth::BluetoothManager::ready);
        let started = async {
            if let Some(ready) = bluetooth_ready {
                ready.await;
            }
        };
        display::spawn(
            &config.display,
            display_receiver,
            coordinator.clone(),
            started,
        );
    }
    while startup_state.borrow().revision == 0 {
        startup_state
            .changed()
            .await
            .context("coordinator stopped during startup")?;
    }
    notify_systemd("READY=1\nSTATUS=Running; Batahola link reconnects independently")?;
    tracing::info!(
        revision = startup_state.borrow().revision,
        "coordinator ready"
    );

    shutdown_signal().await?;
    tracing::info!("shutdown requested; fading out, then amplifier standby");
    notify_systemd("STOPPING=1\nSTATUS=Fading out")?;
    enter_standby_for_shutdown(&coordinator).await;
    coordinator.shutdown().await?;
    task.await.context("coordinator task failed")?;
    persistence
        .flush()
        .await
        .context("flush persistent state during shutdown")?;
    Ok(())
}

/// How long shutdown waits for standby. Batahola bounds its own wait for
/// the fade at 10 s; this covers that plus the amplifier.
const SHUTDOWN_STANDBY_TIMEOUT: Duration = Duration::from_secs(15);

/// Enter standby before exiting, so playing audio fades into pause and the
/// amplifier goes to standby only once it is silent — instead of the
/// amplifier staying on while the audio is cut off underneath it.
async fn enter_standby_for_shutdown(coordinator: &CoordinatorHandle) {
    let mut state = coordinator.subscribe();
    if let Err(error) = coordinator
        .send_acknowledged(Event::ShutdownRequested)
        .await
    {
        tracing::warn!(%error, "could not request standby for shutdown");
        return;
    }
    let standby = state.wait_for(|state| matches!(state.operating_mode, OperatingMode::Standby));
    match tokio::time::timeout(SHUTDOWN_STANDBY_TIMEOUT, standby).await {
        Ok(Ok(_)) => tracing::info!("in standby; exiting"),
        Ok(Err(_)) => tracing::warn!("coordinator stopped before standby was reached"),
        Err(_) => tracing::warn!(
            timeout = ?SHUTDOWN_STANDBY_TIMEOUT,
            "standby not reached in time; exiting anyway"
        ),
    }
}

fn required_startup_events() -> [Event; 1] {
    [Event::AdapterStatus {
        subsystem: Subsystem::Batahola,
        status: AdapterStatus::Unavailable(EffectError::unavailable(
            "waiting for Batahola D-Bus service",
        )),
    }]
}

fn config_path(mut arguments: impl Iterator<Item = std::ffi::OsString>) -> Result<PathBuf> {
    let Some(first) = arguments.next() else {
        return Ok(PathBuf::from(DEFAULT_CONFIG));
    };
    if first != "--config" {
        anyhow::bail!("usage: libretouch-ctrl [--config PATH]");
    }
    let path = arguments.next().context("--config requires a path")?;
    if arguments.next().is_some() {
        anyhow::bail!("usage: libretouch-ctrl [--config PATH]");
    }
    Ok(PathBuf::from(path))
}

async fn shutdown_signal() -> Result<()> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .context("install SIGTERM handler")?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result.context("install SIGINT handler")?,
            _ = terminate.recv() => {},
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c()
        .await
        .context("install interrupt handler")?;
    Ok(())
}

fn notify_systemd(message: &str) -> Result<()> {
    let Some(socket) = std::env::var_os("NOTIFY_SOCKET") else {
        return Ok(());
    };
    let datagram = std::os::unix::net::UnixDatagram::unbound().context("open notify socket")?;
    let path = Path::new(&socket);
    if socket.as_encoded_bytes().first() == Some(&b'@') {
        use std::os::linux::net::SocketAddrExt;
        let address =
            std::os::unix::net::SocketAddr::from_abstract_name(&socket.as_encoded_bytes()[1..])
                .context("parse abstract notify socket")?;
        datagram
            .connect_addr(&address)
            .context("connect notify socket")?;
        datagram
            .send(message.as_bytes())
            .context("send readiness notification")?;
    } else {
        datagram
            .send_to(message.as_bytes(), path)
            .context("send readiness notification")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use libretouch_ctrl_core::{DeviceState, OperatingMode};

    #[test]
    fn parses_config_argument() {
        assert_eq!(
            config_path(["--config".into(), "/tmp/test.toml".into()].into_iter()).unwrap(),
            PathBuf::from("/tmp/test.toml")
        );
    }

    #[test]
    fn disabled_optional_adapters_do_not_force_a_degraded_active_view() {
        let events = required_startup_events();
        assert!(matches!(
            events.as_slice(),
            [Event::AdapterStatus {
                subsystem: Subsystem::Batahola,
                ..
            }]
        ));

        let state = DeviceState {
            operating_mode: OperatingMode::Active,
            ..DeviceState::default()
        };
        assert!(matches!(
            display::DisplayView::from_state(&state),
            display::DisplayView::Active { .. }
        ));
    }
}
