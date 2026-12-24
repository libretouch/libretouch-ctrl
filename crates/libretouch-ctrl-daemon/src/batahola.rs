//! Reconnecting, generation-safe Batahola `Control1` adapter.

use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::batahola_bus::{
    self, ActivationCause, ControlProxy, DAEMON_BUS_NAME, decode_metadata, decode_status,
};
use async_trait::async_trait;
use futures_util::{FutureExt as _, StreamExt as _};
use libretouch_ctrl_core::{
    AdapterStatus, BataholaCommand, EffectError, Event, PlaybackMirror, Subsystem,
};
use thiserror::Error;
use tokio::sync::{RwLock, mpsc};
use zbus::{Connection, proxy::CacheProperties};

const EVENT_CAPACITY: usize = 128;

/// How long to wait for an item to load. A radio station may take several
/// seconds to connect, and what is asked for next, another station above all,
/// must not wait for it. This is enough for Batahola to have the request, so
/// that the next one comes after it, and to refuse what it does not know.
const LOAD_WAIT: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Bus {
    System,
    Session,
}

#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    pub bus: Bus,
    pub address: Option<String>,
    pub command_timeout: Duration,
    pub reconnect_initial: Duration,
    pub reconnect_max: Duration,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BataholaSnapshot {
    pub playback: PlaybackMirror,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BataholaEvent {
    Connected {
        generation: u64,
        snapshot: BataholaSnapshot,
    },
    Observed {
        generation: u64,
        snapshot: BataholaSnapshot,
    },
    SourceActivated {
        generation: u64,
        source_id: String,
        cause: ActivationCause,
    },
    Disconnected {
        generation: u64,
    },
}

#[derive(Debug, Default)]
pub struct CoordinatorBridge {
    generation: u64,
}

impl CoordinatorBridge {
    #[must_use]
    pub fn map(&mut self, event: BataholaEvent) -> Vec<Event> {
        match event {
            BataholaEvent::Connected {
                generation,
                snapshot,
            } => {
                self.generation = generation;
                vec![
                    Event::AdapterStatus {
                        subsystem: Subsystem::Batahola,
                        status: AdapterStatus::Available,
                    },
                    Event::PlaybackObserved(snapshot.playback),
                ]
            }
            BataholaEvent::Observed {
                generation,
                snapshot,
            } if generation == self.generation => {
                vec![Event::PlaybackObserved(snapshot.playback)]
            }
            BataholaEvent::SourceActivated {
                generation,
                source_id,
                cause: ActivationCause::PluginInitiated,
            } if generation == self.generation => {
                tracing::debug!(%source_id, "Batahola source initiated activation");
                vec![Event::SourcePluginActivated]
            }
            BataholaEvent::Disconnected { generation } if generation == self.generation => {
                self.generation = 0;
                vec![
                    Event::PlaybackObserved(PlaybackMirror::default()),
                    Event::AdapterStatus {
                        subsystem: Subsystem::Batahola,
                        status: AdapterStatus::Unavailable(EffectError::unavailable(
                            "Batahola D-Bus name has no owner",
                        )),
                    },
                ]
            }
            _ => Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum PortError {
    #[error("Batahola is unavailable")]
    Unavailable,
    #[error("Batahola command timed out")]
    Timeout,
    #[error("Batahola rejected the command")]
    Rejected,
    #[error("Batahola returned an invalid protocol value")]
    Protocol,
}

#[async_trait]
pub trait BataholaPort: Send + Sync + std::fmt::Debug {
    #[allow(dead_code)] // Stage 5 state/API reads the adapter's coherent cached snapshot.
    async fn snapshot(&self) -> Result<BataholaSnapshot, PortError>;
    async fn command(&self, command: BataholaCommand) -> Result<(), PortError>;
    fn take_events(&mut self) -> mpsc::Receiver<BataholaEvent>;
}

#[derive(Clone, Debug)]
struct Current {
    generation: u64,
    proxy: ControlProxy<'static>,
    snapshot: BataholaSnapshot,
}

#[derive(Debug)]
pub struct ZbusBatahola {
    current: Arc<RwLock<Option<Current>>>,
    events: Option<mpsc::Receiver<BataholaEvent>>,
    command_timeout: Duration,
}

impl ZbusBatahola {
    #[must_use]
    pub fn spawn(config: &RuntimeConfig) -> Self {
        let current = Arc::new(RwLock::new(None));
        let (event_sender, events) = mpsc::channel(EVENT_CAPACITY);
        let runtime = config.clone();
        tokio::spawn(reconnect_loop(Arc::clone(&current), event_sender, runtime));
        Self {
            current,
            events: Some(events),
            command_timeout: config.command_timeout,
        }
    }

    async fn current(&self) -> Result<Current, PortError> {
        self.current
            .read()
            .await
            .clone()
            .ok_or(PortError::Unavailable)
    }

    async fn generation_is_current(&self, generation: u64) -> bool {
        self.current
            .read()
            .await
            .as_ref()
            .is_some_and(|current| current.generation == generation)
    }
}

#[async_trait]
impl BataholaPort for ZbusBatahola {
    async fn snapshot(&self) -> Result<BataholaSnapshot, PortError> {
        Ok(self.current().await?.snapshot)
    }

    async fn command(&self, command: BataholaCommand) -> Result<(), PortError> {
        let current = self.current().await?;
        let proxy = current.proxy;
        let call = async move {
            match command {
                BataholaCommand::Play => proxy.play().await,
                BataholaCommand::Pause => proxy.pause().await,
                BataholaCommand::Next => proxy.next().await,
                BataholaCommand::Previous => proxy.previous().await,
                BataholaCommand::SetVolume(volume) => proxy.set_volume(volume).await,
                BataholaCommand::SetMuted(muted) => proxy.set_muted(muted).await,
                BataholaCommand::SelectSource(source) => proxy.activate_source(&source).await,
                BataholaCommand::ActivateSourceItem { source_id, item_id } => {
                    return load_item(proxy, source_id, item_id).await;
                }
                BataholaCommand::Suspend { .. } => proxy.suspend().await,
                BataholaCommand::Resume { .. } => proxy.resume().await,
            }
            .map_err(classify_call_error)
        };
        match tokio::time::timeout(self.command_timeout, call).await {
            Ok(result) => result?,
            Err(_) => return Err(PortError::Timeout),
        }
        if self.generation_is_current(current.generation).await {
            Ok(())
        } else {
            Err(PortError::Unavailable)
        }
    }

    fn take_events(&mut self) -> mpsc::Receiver<BataholaEvent> {
        self.events
            .take()
            .expect("Batahola event receiver may only be taken once")
    }
}

#[allow(clippy::needless_pass_by_value)] // `Result::map_err` supplies an owned zbus error.
/// Ask for an item, and leave it to Batahola if that takes longer than
/// [`LOAD_WAIT`]: whether it plays shows in the status.
async fn load_item(
    proxy: ControlProxy<'static>,
    source_id: String,
    item_id: String,
) -> Result<(), PortError> {
    let mut load = tokio::spawn(async move {
        proxy
            .activate_source_item(&source_id, &item_id)
            .await
            .map_err(classify_call_error)
    });
    if let Ok(done) = tokio::time::timeout(LOAD_WAIT, &mut load).await {
        return done.unwrap_or(Err(PortError::Unavailable));
    }
    tokio::spawn(async move {
        if let Ok(Err(error)) = load.await {
            tracing::warn!(?error, "the chosen item did not load");
        }
    });
    Ok(())
}

// By value, to fit `map_err`.
#[allow(clippy::needless_pass_by_value)]
fn classify_call_error(error: zbus::Error) -> PortError {
    match error {
        zbus::Error::MethodError(..) => PortError::Rejected,
        _ => PortError::Unavailable,
    }
}

async fn connect(config: &RuntimeConfig) -> zbus::Result<Connection> {
    if let Some(address) = &config.address {
        zbus::connection::Builder::address(address.as_str())
            .build()
            .await
    } else {
        match config.bus {
            Bus::System => Connection::system().await,
            Bus::Session => Connection::session().await,
        }
    }
}

/// What the times of this program count from.
pub fn epoch() -> Instant {
    static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
    *EPOCH
}

async fn reconnect_loop(
    current: Arc<RwLock<Option<Current>>>,
    events: mpsc::Sender<BataholaEvent>,
    config: RuntimeConfig,
) {
    let epoch = epoch();
    let mut generation = 0u64;
    let mut attempt = 0u32;
    loop {
        generation = generation.wrapping_add(1).max(1);
        match connect_generation(generation, &config, epoch, &current, &events).await {
            Ok(()) => attempt = 0,
            Err(error) => {
                tracing::debug!(?error, attempt, "Batahola connection attempt failed");
                attempt = attempt.saturating_add(1);
            }
        }
        let delay = jittered_backoff(&config, attempt);
        wait_for_daemon(&config, delay).await;
    }
}

/// Sleep for `delay`, but stop early once `org.batahola.Daemon` has an owner.
///
/// The backoff alone is a poll: with the cap at 30 seconds, a Batahola that
/// died and came back two seconds later still left the device showing
/// DEGRADED for most of a minute after the stack was healthy again. The bus
/// already knows the moment the name is taken, so the backoff only has to
/// stay as the upper bound for the cases it cannot report -- no bus, or a
/// daemon that owns the name but does not answer.
async fn wait_for_daemon(config: &RuntimeConfig, delay: Duration) {
    let listening = async {
        let connection = connect(config).await.ok()?;
        let dbus = zbus::fdo::DBusProxy::new(&connection).await.ok()?;
        // Subscribe before asking, or an owner appearing between the two
        // steps is reported by neither and the wait runs its full length.
        let mut changes = dbus
            .receive_name_owner_changed_with_args(&[(0, DAEMON_BUS_NAME)])
            .await
            .ok()?;
        let name = zbus::names::BusName::try_from(DAEMON_BUS_NAME).ok()?;
        if dbus.name_has_owner(name).await.ok()? {
            return Some(());
        }
        while let Some(signal) = changes.next().await {
            if signal
                .args()
                .is_ok_and(|args| args.new_owner().as_ref().is_some())
            {
                return Some(());
            }
        }
        None
    };
    let _ = tokio::time::timeout(delay, listening).await;
}

#[allow(clippy::too_many_lines)]
async fn connect_generation(
    generation: u64,
    config: &RuntimeConfig,
    epoch: Instant,
    current: &RwLock<Option<Current>>,
    events: &mpsc::Sender<BataholaEvent>,
) -> Result<(), PortError> {
    let connection = connect(config).await.map_err(|_| PortError::Unavailable)?;
    let proxy = ControlProxy::builder(&connection)
        .cache_properties(CacheProperties::Lazily)
        .build()
        .await
        .map_err(|_| PortError::Unavailable)?;
    // Reads for the initial snapshot deliberately bypass the signal proxy's
    // cache. Otherwise an older `GetAll` reply can overwrite a newer property
    // signal in the cache and defeat snapshot/delta reconciliation.
    let snapshot_proxy = ControlProxy::builder(&connection)
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|_| PortError::Unavailable)?;

    // Register every match rule first. Property-stream caches and signal queues
    // then preserve changes which race the sequential initial property reads.
    let mut owner = proxy
        .inner()
        .receive_owner_changed()
        .await
        .map_err(|_| PortError::Unavailable)?;
    let mut status = proxy.receive_status_changed().await;
    let mut source = proxy.receive_active_source_changed().await;
    let mut metadata_stream = proxy.receive_metadata_changed().await;
    let mut volume = proxy.receive_volume_changed().await;
    let mut muted = proxy.receive_muted_changed().await;
    let mut suspended = proxy.receive_suspended_changed().await;
    let mut activated = proxy
        .receive_source_activated()
        .await
        .map_err(|_| PortError::Unavailable)?;
    let mut sources = proxy
        .receive_sources_changed()
        .await
        .map_err(|_| PortError::Unavailable)?;
    let mut position = proxy
        .receive_position_changed()
        .await
        .map_err(|_| PortError::Unavailable)?;

    let mut snapshot = read_snapshot(&snapshot_proxy, epoch).await?;
    // Drain property notifications already cached while the snapshot was read.
    while let Some(()) = apply_one_buffered_delta(
        &mut snapshot,
        epoch,
        &mut status,
        &mut source,
        &mut metadata_stream,
        &mut volume,
        &mut muted,
        &mut suspended,
    )
    .await?
    {}
    while let Some(Some(signal)) = sources.next().now_or_never() {
        let args = signal.args().map_err(|_| PortError::Protocol)?;
        snapshot.playback.available_sources = source_names(args.sources());
    }

    *current.write().await = Some(Current {
        generation,
        proxy: proxy.clone(),
        snapshot: snapshot.clone(),
    });
    if events
        .send(BataholaEvent::Connected {
            generation,
            snapshot: snapshot.clone(),
        })
        .await
        .is_err()
    {
        return Ok(());
    }

    let monitor_result: Result<(), PortError> = async {
        loop {
            let changed = tokio::select! {
            owner = owner.next() => {
                // A direct old-owner -> new-owner handover may not expose a
                // separate ownerless interval. Any owner notification ends
                // this generation so the replacement gets a fresh snapshot.
                let _ = owner;
                break;
            }
            value = status.next() => {
                let status = decode_status(value.ok_or(PortError::Unavailable)?.get().await.map_err(|_| PortError::Unavailable)?);
                snapshot.playback.set_status(status, epoch.elapsed());
                true
            }
            value = source.next() => {
                snapshot.playback.active_source = nonempty(value.ok_or(PortError::Unavailable)?.get().await.map_err(|_| PortError::Unavailable)?);
                true
            }
            value = metadata_stream.next() => {
                snapshot.playback.metadata = decode_metadata(&value.ok_or(PortError::Unavailable)?.get().await.map_err(|_| PortError::Unavailable)?);
                true
            }
            value = volume.next() => {
                snapshot.playback.volume = normalize_volume(value.ok_or(PortError::Unavailable)?.get().await.map_err(|_| PortError::Unavailable)?);
                true
            }
            value = muted.next() => {
                snapshot.playback.muted = value.ok_or(PortError::Unavailable)?.get().await.map_err(|_| PortError::Unavailable)?;
                true
            }
            value = suspended.next() => {
                snapshot.playback.suspended = value.ok_or(PortError::Unavailable)?.get().await.map_err(|_| PortError::Unavailable)?;
                true
            }
            signal = activated.next() => {
                let signal = signal.ok_or(PortError::Unavailable)?;
                let args = signal.args().map_err(|_| PortError::Protocol)?;
                events.send(BataholaEvent::SourceActivated {
                    generation,
                    source_id: (*args.source_id()).to_owned(),
                    cause: ActivationCause::from_u8(*args.cause()),
                }).await.map_err(|_| PortError::Unavailable)?;
                false
            }
            signal = sources.next() => {
                let signal = signal.ok_or(PortError::Unavailable)?;
                let args = signal.args().map_err(|_| PortError::Protocol)?;
                snapshot.playback.available_sources = source_names(args.sources());
                true
            }
            signal = position.next() => {
                let signal = signal.ok_or(PortError::Unavailable)?;
                let args = signal.args().map_err(|_| PortError::Protocol)?;
                let position = Duration::from_micros(*args.position_us());
                snapshot.playback.observe_position(position, epoch.elapsed())
            }
            };
            if changed {
                update_current(current, generation, &snapshot).await;
                events
                    .send(BataholaEvent::Observed {
                        generation,
                        snapshot: snapshot.clone(),
                    })
                    .await
                    .map_err(|_| PortError::Unavailable)?;
            }
        }
        Ok(())
    }
    .await;

    let removed = {
        let mut slot = current.write().await;
        if slot
            .as_ref()
            .is_some_and(|value| value.generation == generation)
        {
            *slot = None;
            true
        } else {
            false
        }
    };
    if removed {
        let _ = events
            .send(BataholaEvent::Disconnected { generation })
            .await;
    }
    monitor_result
}

async fn read_snapshot(
    proxy: &ControlProxy<'_>,
    epoch: Instant,
) -> Result<BataholaSnapshot, PortError> {
    let (status, source, metadata_map, volume, muted, suspended, sources) = tokio::try_join!(
        proxy.status(),
        proxy.active_source(),
        proxy.metadata(),
        proxy.volume(),
        proxy.muted(),
        proxy.suspended(),
        proxy.list_sources(),
    )
    .map_err(|_| PortError::Unavailable)?;
    let _ = epoch;
    Ok(BataholaSnapshot {
        playback: PlaybackMirror {
            connected: true,
            suspended,
            status: decode_status(status),
            active_source: nonempty(source),
            available_sources: source_names(&sources),
            volume: normalize_volume(volume),
            muted,
            metadata: decode_metadata(&metadata_map),
            position: None,
        },
    })
}

fn source_names(
    sources: &[batahola_bus::SourceDescriptor],
) -> std::collections::BTreeMap<String, String> {
    sources
        .iter()
        .map(|source| (source.id.trim(), source.display_name.trim()))
        .filter(|(id, _)| !id.is_empty() && id.len() <= libretouch_ctrl_core::MAX_IDENTIFIER_BYTES)
        .map(|(id, name)| (id.to_owned(), name.to_owned()))
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn apply_one_buffered_delta(
    snapshot: &mut BataholaSnapshot,
    _epoch: Instant,
    status: &mut (impl futures_util::Stream<Item = zbus::proxy::PropertyChanged<'static, u8>> + Unpin),
    source: &mut (
             impl futures_util::Stream<Item = zbus::proxy::PropertyChanged<'static, String>> + Unpin
         ),
    metadata_stream: &mut (
             impl futures_util::Stream<
        Item = zbus::proxy::PropertyChanged<'static, batahola_bus::MetadataMap>,
    > + Unpin
         ),
    volume: &mut (impl futures_util::Stream<Item = zbus::proxy::PropertyChanged<'static, f64>> + Unpin),
    muted: &mut (impl futures_util::Stream<Item = zbus::proxy::PropertyChanged<'static, bool>> + Unpin),
    suspended: &mut (
             impl futures_util::Stream<Item = zbus::proxy::PropertyChanged<'static, bool>> + Unpin
         ),
) -> Result<Option<()>, PortError> {
    if let Some(Some(value)) = status.next().now_or_never() {
        snapshot.playback.status =
            decode_status(value.get().await.map_err(|_| PortError::Unavailable)?);
    } else if let Some(Some(value)) = source.next().now_or_never() {
        snapshot.playback.active_source =
            nonempty(value.get().await.map_err(|_| PortError::Unavailable)?);
    } else if let Some(Some(value)) = metadata_stream.next().now_or_never() {
        snapshot.playback.metadata =
            decode_metadata(&value.get().await.map_err(|_| PortError::Unavailable)?);
    } else if let Some(Some(value)) = volume.next().now_or_never() {
        snapshot.playback.volume =
            normalize_volume(value.get().await.map_err(|_| PortError::Unavailable)?);
    } else if let Some(Some(value)) = muted.next().now_or_never() {
        snapshot.playback.muted = value.get().await.map_err(|_| PortError::Unavailable)?;
    } else if let Some(Some(value)) = suspended.next().now_or_never() {
        snapshot.playback.suspended = value.get().await.map_err(|_| PortError::Unavailable)?;
    } else {
        return Ok(None);
    }
    Ok(Some(()))
}

async fn update_current(
    current: &RwLock<Option<Current>>,
    generation: u64,
    snapshot: &BataholaSnapshot,
) {
    let mut slot = current.write().await;
    if let Some(value) = slot.as_mut().filter(|value| value.generation == generation) {
        value.snapshot.clone_from(snapshot);
    }
}

fn nonempty(value: String) -> Option<String> {
    (!value.trim().is_empty()).then_some(value)
}

fn normalize_volume(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn jittered_backoff(config: &RuntimeConfig, attempt: u32) -> Duration {
    let factor = 1u32.checked_shl(attempt.min(16)).unwrap_or(u32::MAX);
    let base = config
        .reconnect_initial
        .saturating_mul(factor)
        .min(config.reconnect_max);
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    let percent = 90 + (seed % 21);
    base.saturating_mul(percent) / 100
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::batahola_bus::{DAEMON_OBJECT_PATH, MetadataMap};
    use tokio::sync::{Mutex, Notify};
    use zbus::object_server::SignalEmitter;

    use libretouch_ctrl_core::PlaybackStatus;

    use super::*;

    #[derive(Debug)]
    struct PrivateBus {
        child: Child,
        address: String,
    }

    impl PrivateBus {
        fn start() -> Self {
            let mut child = Command::new("dbus-daemon")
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
    }

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    #[derive(Clone, Debug)]
    struct FakeControl {
        state: Arc<Mutex<FakeState>>,
        play_calls: Arc<AtomicUsize>,
        play_delay: Duration,
        /// The items asked for.
        loads: Arc<Mutex<Vec<String>>>,
        load_delay: Duration,
        status_reads: Arc<AtomicUsize>,
        status_read_started: Arc<Notify>,
        first_status_delay: Duration,
    }

    #[derive(Debug)]
    struct FakeState {
        status: u8,
        source: String,
        volume: f64,
        muted: bool,
        suspended: bool,
    }

    impl Default for FakeControl {
        fn default() -> Self {
            Self {
                state: Arc::new(Mutex::new(FakeState {
                    status: 2,
                    source: "radio".into(),
                    volume: 0.4,
                    muted: false,
                    suspended: false,
                })),
                play_calls: Arc::new(AtomicUsize::new(0)),
                play_delay: Duration::ZERO,
                loads: Arc::default(),
                load_delay: Duration::ZERO,
                status_reads: Arc::new(AtomicUsize::new(0)),
                status_read_started: Arc::new(Notify::new()),
                first_status_delay: Duration::ZERO,
            }
        }
    }

    #[allow(clippy::unused_async, clippy::used_underscore_binding)]
    #[zbus::interface(name = "org.batahola.Control1")]
    impl FakeControl {
        async fn play(&self) {
            self.play_calls.fetch_add(1, Ordering::Relaxed);
            tokio::time::sleep(self.play_delay).await;
        }
        async fn pause(&self) {}
        async fn stop(&self) {}
        async fn next(&self) {}
        async fn previous(&self) {}
        async fn seek(&self, position_us: u64) {
            let _ = position_us;
        }
        async fn activate_source(&self, source_id: &str) {
            self.state.lock().await.source = source_id.to_owned();
        }
        async fn activate_source_item(&self, source_id: &str, item_id: &str) {
            self.state.lock().await.source = source_id.to_owned();
            self.loads.lock().await.push(item_id.to_owned());
            tokio::time::sleep(self.load_delay).await;
        }
        async fn suspend(&self) {
            self.state.lock().await.suspended = true;
        }
        async fn resume(&self) {
            self.state.lock().await.suspended = false;
        }
        async fn list_sources(&self) -> Vec<batahola_bus::SourceDescriptor> {
            Vec::new()
        }
        async fn browse(&self, source_id: &str, path: &str) -> Vec<MetadataMap> {
            let _ = (source_id, path);
            Vec::new()
        }
        async fn search(&self, source_id: &str, query: &str, limit: u32) -> Vec<MetadataMap> {
            let _ = (source_id, query, limit);
            Vec::new()
        }

        #[zbus(property)]
        async fn suspended(&self) -> bool {
            self.state.lock().await.suspended
        }
        #[zbus(property)]
        async fn volume(&self) -> f64 {
            self.state.lock().await.volume
        }
        #[zbus(property)]
        async fn set_volume(&self, value: f64) {
            self.state.lock().await.volume = value;
        }
        #[zbus(property)]
        async fn muted(&self) -> bool {
            self.state.lock().await.muted
        }
        #[zbus(property)]
        async fn set_muted(&self, value: bool) {
            self.state.lock().await.muted = value;
        }
        #[zbus(property)]
        async fn status(&self) -> u8 {
            let status = self.state.lock().await.status;
            if self.status_reads.fetch_add(1, Ordering::Relaxed) == 0 {
                self.status_read_started.notify_waiters();
                tokio::time::sleep(self.first_status_delay).await;
            }
            status
        }
        #[zbus(property)]
        async fn active_source(&self) -> String {
            self.state.lock().await.source.clone()
        }
        #[zbus(property)]
        async fn metadata(&self) -> MetadataMap {
            MetadataMap::new()
        }

        #[zbus(signal)]
        async fn sources_changed(
            emitter: &SignalEmitter<'_>,
            sources: Vec<batahola_bus::SourceDescriptor>,
        ) -> zbus::Result<()>;
        #[zbus(signal)]
        async fn source_activated(
            emitter: &SignalEmitter<'_>,
            source_id: &str,
            cause: u8,
        ) -> zbus::Result<()>;
        #[zbus(signal)]
        async fn position_changed(
            emitter: &SignalEmitter<'_>,
            position_us: u64,
        ) -> zbus::Result<()>;
    }

    async fn serve(address: &str, control: FakeControl) -> Connection {
        zbus::connection::Builder::address(address)
            .name(DAEMON_BUS_NAME)
            .serve_at(DAEMON_OBJECT_PATH, control)
            .build()
            .await
            .unwrap()
    }

    fn test_config(address: String) -> RuntimeConfig {
        RuntimeConfig {
            bus: Bus::Session,
            address: Some(address),
            command_timeout: Duration::from_millis(50),
            reconnect_initial: Duration::from_millis(10),
            reconnect_max: Duration::from_millis(50),
        }
    }

    async fn next_connected(events: &mut mpsc::Receiver<BataholaEvent>) -> (u64, BataholaSnapshot) {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let BataholaEvent::Connected {
                    generation,
                    snapshot,
                } = events.recv().await.expect("adapter event stream")
                {
                    break (generation, snapshot);
                }
            }
        })
        .await
        .expect("adapter connected")
    }

    #[test]
    fn backoff_is_capped_and_jitter_stays_bounded() {
        let config = RuntimeConfig {
            bus: Bus::Session,
            address: None,
            command_timeout: Duration::from_secs(1),
            reconnect_initial: Duration::from_millis(100),
            reconnect_max: Duration::from_secs(2),
        };
        let delay = jittered_backoff(&config, 60);
        assert!((Duration::from_millis(1_800)..=Duration::from_millis(2_200)).contains(&delay));
    }

    #[test]
    fn coordinator_bridge_ignores_stale_generations_and_distinguishes_plugin_wake() {
        let mut bridge = CoordinatorBridge::default();
        let snapshot = BataholaSnapshot {
            playback: PlaybackMirror {
                connected: true,
                ..PlaybackMirror::default()
            },
        };
        assert_eq!(
            bridge
                .map(BataholaEvent::Connected {
                    generation: 7,
                    snapshot: snapshot.clone(),
                })
                .len(),
            2
        );
        assert!(
            bridge
                .map(BataholaEvent::Observed {
                    generation: 6,
                    snapshot,
                })
                .is_empty()
        );
        assert_eq!(
            bridge.map(BataholaEvent::SourceActivated {
                generation: 7,
                source_id: "bluetooth".into(),
                cause: ActivationCause::PluginInitiated,
            }),
            vec![Event::SourcePluginActivated]
        );
        assert!(
            bridge
                .map(BataholaEvent::SourceActivated {
                    generation: 7,
                    source_id: "radio".into(),
                    cause: ActivationCause::UserSelected,
                })
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_daemon_that_appears_late_is_picked_up_without_waiting_out_the_backoff() {
        // The device symptom this exists for: PipeWire crashed, Batahola went
        // with it and was back two seconds later, and the panel still read
        // DEGRADED for most of a minute because the adapter was asleep in its
        // capped backoff. A reconnect_max far longer than the test's patience
        // makes a regression here a failure rather than a slow pass.
        let bus = PrivateBus::start();
        let config = RuntimeConfig {
            reconnect_initial: Duration::from_secs(30),
            reconnect_max: Duration::from_secs(30),
            ..test_config(bus.address.clone())
        };
        let mut adapter = ZbusBatahola::spawn(&config);
        let mut events = adapter.take_events();

        // Let the first attempt fail against a bus with no daemon on it, so
        // the adapter is inside the backoff when the name is taken.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _connection = serve(&bus.address, FakeControl::default()).await;

        let (generation, _) = next_connected(&mut events).await;
        assert_eq!(generation, 2, "the first attempt found no daemon");
    }

    /// The next event that is not a snapshot. One may repeat the last: a change
    /// is reported by its signal and by the read that follows a connection.
    async fn next_change(events: &mut mpsc::Receiver<BataholaEvent>) -> BataholaEvent {
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                match events.recv().await.expect("event stream") {
                    BataholaEvent::Observed { .. } => {}
                    event => break event,
                }
            }
        })
        .await
        .expect("an event other than a snapshot")
    }

    #[tokio::test]
    async fn private_bus_snapshot_delta_disconnect_and_fresh_generation() {
        let bus = PrivateBus::start();
        let control = FakeControl::default();
        let state = Arc::clone(&control.state);
        let signal_control = control.clone();
        let first_connection = serve(&bus.address, control).await;
        let mut adapter = ZbusBatahola::spawn(&test_config(bus.address.clone()));
        let mut events = adapter.take_events();
        let (first_generation, snapshot) = next_connected(&mut events).await;
        assert_eq!(snapshot.playback.status, PlaybackStatus::Paused);
        assert_eq!(snapshot.playback.active_source.as_deref(), Some("radio"));

        state.lock().await.status = 1;
        let emitter = SignalEmitter::new(&first_connection, DAEMON_OBJECT_PATH).unwrap();
        signal_control.status_changed(&emitter).await.unwrap();
        let observed = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if let Some(BataholaEvent::Observed { snapshot, .. }) = events.recv().await
                    && snapshot.playback.status == PlaybackStatus::Playing
                {
                    break snapshot;
                }
            }
        })
        .await
        .expect("property delta observed");
        assert_eq!(observed.playback.status, PlaybackStatus::Playing);

        FakeControl::source_activated(
            &emitter,
            "bluetooth",
            ActivationCause::PluginInitiated.as_u8(),
        )
        .await
        .unwrap();
        let activation = next_change(&mut events).await;
        assert_eq!(
            activation,
            BataholaEvent::SourceActivated {
                generation: first_generation,
                source_id: "bluetooth".into(),
                cause: ActivationCause::PluginInitiated,
            }
        );

        drop(emitter);
        drop(first_connection);
        let disconnected = next_change(&mut events).await;
        assert_eq!(
            disconnected,
            BataholaEvent::Disconnected {
                generation: first_generation
            }
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), events.recv())
                .await
                .is_err(),
            "owner loss must publish exactly one disconnect"
        );

        let replacement = FakeControl::default();
        replacement.state.lock().await.source = "aux".into();
        let _second_connection = serve(&bus.address, replacement).await;
        let (second_generation, snapshot) = next_connected(&mut events).await;
        assert!(second_generation > first_generation);
        assert_eq!(snapshot.playback.active_source.as_deref(), Some("aux"));
    }

    #[tokio::test]
    async fn property_change_racing_initial_snapshot_is_reconciled() {
        let bus = PrivateBus::start();
        let control = FakeControl {
            first_status_delay: Duration::from_millis(100),
            ..FakeControl::default()
        };
        let state = Arc::clone(&control.state);
        let status_read_started = Arc::clone(&control.status_read_started);
        let signal_control = control.clone();
        let connection = serve(&bus.address, control).await;
        let mut adapter = ZbusBatahola::spawn(&test_config(bus.address.clone()));
        let mut events = adapter.take_events();

        tokio::time::timeout(Duration::from_secs(1), status_read_started.notified())
            .await
            .expect("initial Status read started");
        state.lock().await.status = 1;
        let emitter = SignalEmitter::new(&connection, DAEMON_OBJECT_PATH).unwrap();
        signal_control.status_changed(&emitter).await.unwrap();

        let (_, snapshot) = next_connected(&mut events).await;
        assert_eq!(
            snapshot.playback.status,
            PlaybackStatus::Playing,
            "the buffered delta must win over the older snapshot value"
        );
    }

    #[tokio::test]
    async fn an_item_that_loads_slowly_holds_up_nothing_after_it() {
        let bus = PrivateBus::start();
        let control = FakeControl {
            load_delay: Duration::from_secs(20),
            ..FakeControl::default()
        };
        let loads = Arc::clone(&control.loads);
        let _connection = serve(&bus.address, control).await;
        let mut config = test_config(bus.address.clone());
        config.command_timeout = Duration::from_secs(10);
        let mut adapter = ZbusBatahola::spawn(&config);
        let mut events = adapter.take_events();
        next_connected(&mut events).await;

        let start = Instant::now();
        for item in ["one", "two", "three"] {
            let command = BataholaCommand::ActivateSourceItem {
                source_id: "radio".into(),
                item_id: item.into(),
            };
            assert_eq!(adapter.command(command).await, Ok(()));
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(*loads.lock().await, ["one", "two", "three"]);
    }

    #[tokio::test]
    async fn command_deadline_does_not_retry_timed_out_call() {
        let bus = PrivateBus::start();
        let control = FakeControl {
            play_delay: Duration::from_millis(200),
            ..FakeControl::default()
        };
        let play_calls = Arc::clone(&control.play_calls);
        let _connection = serve(&bus.address, control).await;
        let mut config = test_config(bus.address.clone());
        config.command_timeout = Duration::from_millis(20);
        let mut adapter = ZbusBatahola::spawn(&config);
        let mut events = adapter.take_events();
        next_connected(&mut events).await;

        assert_eq!(
            adapter.command(BataholaCommand::Play).await,
            Err(PortError::Timeout)
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(play_calls.load(Ordering::Relaxed), 1);
    }
}
