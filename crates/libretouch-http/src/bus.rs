//! The ports over D-Bus: libretouch-ctrl's `org.libretouch.Control1` and
//! Batahola's `org.batahola.Control1`.
//!
//! Each watches its daemon's `PropertiesChanged` (and signals) and turns them
//! into resource names for the event stream.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use batahola_core::SourceCapabilities;
use batahola_ipc::metadata;
use futures_util::StreamExt as _;
use libretouch_control_ipc::{ControlProxy, PresetEntry, mode, wifi};
use tokio::sync::broadcast;
use zbus::Connection;
use zbus::fdo::{self, PropertiesProxy};
use zbus::names::InterfaceName;

use crate::ports::{
    API_VERSION, Availability, BluetoothView, Device, DeviceView, ItemEdit, ItemView, Mode,
    Outcome, PlaybackStatus, PlaybackView, Player, PortError, PortResult, PowerView, PresetView,
    SoundView, SourceView, TrackView, Transport, VolumeView, WifiNetworkView, WifiState, WifiView,
};

/// Map a D-Bus failure onto what the API reports. By value, to fit
/// `map_err`.
#[allow(clippy::needless_pass_by_value)]
fn port_error(error: zbus::Error) -> PortError {
    let (name, detail) = match &error {
        zbus::Error::MethodError(name, detail, _) => {
            (name.as_str().to_owned(), detail.clone().unwrap_or_default())
        }
        zbus::Error::FDO(inner) => match inner.as_ref() {
            fdo::Error::ServiceUnknown(detail)
            | fdo::Error::NameHasNoOwner(detail)
            | fdo::Error::NoReply(detail) => return PortError::Unavailable(detail.clone()),
            fdo::Error::InvalidArgs(detail) => return PortError::Invalid(detail.clone()),
            fdo::Error::UnknownObject(_) => return PortError::NotFound,
            // The generic error, whose text is all there is to it.
            fdo::Error::Failed(detail) => return PortError::Failed(detail.clone()),
            other => return PortError::Failed(other.to_string()),
        },
        zbus::Error::InputOutput(_) | zbus::Error::Handshake(_) => {
            return PortError::Unavailable(error.to_string());
        }
        other => return PortError::Failed(other.to_string()),
    };
    match name.as_str() {
        "org.freedesktop.DBus.Error.ServiceUnknown"
        | "org.freedesktop.DBus.Error.NameHasNoOwner"
        | "org.freedesktop.DBus.Error.NoReply" => PortError::Unavailable(detail),
        "org.freedesktop.DBus.Error.InvalidArgs" => PortError::Invalid(detail),
        "org.freedesktop.DBus.Error.UnknownObject" => PortError::NotFound,
        libretouch_control_ipc::errors::BUSY => PortError::Busy,
        "org.freedesktop.DBus.Error.Failed" => PortError::Failed(detail),
        _ => PortError::Failed(format!("{name}: {detail}")),
    }
}

/// Forward `PropertiesChanged` of `interface` on `destination`/`path` as
/// resource names, and `all` of them when a new process takes `destination`:
/// a restarted daemon starts from its own state without announcing it.
async fn watch_properties(
    connection: Connection,
    destination: &'static str,
    path: &'static str,
    interface: &'static str,
    map: fn(&str) -> &'static [&'static str],
    all: &'static [&'static str],
    changed: broadcast::Sender<&'static str>,
) {
    let properties = async {
        PropertiesProxy::builder(&connection)
            .destination(destination)
            .path(path)
            .build()
            .await
    };
    let properties: zbus::Result<PropertiesProxy<'_>> = properties.await;
    let properties = match properties {
        Ok(properties) => properties,
        Err(error) => {
            tracing::error!(%error, destination, "cannot watch properties");
            return;
        }
    };
    let Ok(mut stream) = properties.receive_properties_changed().await else {
        tracing::error!(destination, "cannot watch properties");
        return;
    };
    let Ok(mut owners) = properties.inner().receive_owner_changed().await else {
        tracing::error!(destination, "cannot watch for restarts");
        return;
    };
    let wanted = InterfaceName::from_static_str_unchecked(interface);
    loop {
        let signal = tokio::select! {
            owner = owners.next() => match owner {
                Some(owner) => {
                    for resource in all.iter().filter(|_| owner.is_some()) {
                        let _ = changed.send(resource);
                    }
                    continue;
                }
                None => return,
            },
            signal = stream.next() => match signal {
                Some(signal) => signal,
                None => return,
            },
        };
        let Ok(args) = signal.args() else { continue };
        if args.interface_name() != &wanted {
            continue;
        }
        let names: Vec<String> = args
            .changed_properties()
            .keys()
            .map(ToString::to_string)
            .chain(
                args.invalidated_properties()
                    .iter()
                    .map(ToString::to_string),
            )
            .collect();
        for name in names {
            for resource in map(&name) {
                let _ = changed.send(resource);
            }
        }
    }
}

// --- libretouch-ctrl ----------------------------------------------------

#[derive(Debug)]
pub struct CtrlBus {
    proxy: ControlProxy<'static>,
    answers: broadcast::Sender<(String, Outcome)>,
    changed: broadcast::Sender<&'static str>,
}

fn ctrl_resources(property: &str) -> &'static [&'static str] {
    match property {
        "Mode" => &["power"],
        "DeviceName" | "HasDisplay" => &["device"],
        "Presets" => &["presets"],
        "BluetoothPairing" => &["bluetooth"],
        "Wifi" => &["wifi"],
        _ => &[],
    }
}

impl CtrlBus {
    pub async fn new(connection: &Connection) -> zbus::Result<Arc<Self>> {
        let proxy = ControlProxy::builder(connection)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await?;
        let bus = Arc::new(Self {
            proxy,
            answers: broadcast::channel(16).0,
            changed: broadcast::channel(64).0,
        });
        tokio::spawn(watch_properties(
            connection.clone(),
            libretouch_control_ipc::BUS_NAME,
            libretouch_control_ipc::OBJECT_PATH,
            libretouch_control_ipc::INTERFACE,
            ctrl_resources,
            &["device", "power", "presets", "bluetooth", "wifi"],
            bus.changed.clone(),
        ));
        let mut results = bus.proxy.receive_confirmation_result().await?;
        let answers = bus.answers.clone();
        tokio::spawn(async move {
            while let Some(signal) = results.next().await {
                let Ok(args) = signal.args() else { continue };
                if let Some(outcome) = Outcome::parse(args.result()) {
                    let _ = answers.send(((*args.id()).to_owned(), outcome));
                }
            }
        });
        Ok(bus)
    }
}

fn non_empty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

fn preset_view(entry: PresetEntry) -> PresetView {
    let availability = match entry.availability.as_str() {
        "available" => Availability::Available,
        "unavailable" => Availability::Unavailable,
        _ => Availability::Empty,
    };
    PresetView {
        slot: entry.slot,
        source_id: non_empty(entry.source_id),
        item_id: non_empty(entry.item_id),
        title: non_empty(entry.title),
        subtitle: non_empty(entry.subtitle),
        availability,
    }
}

#[async_trait]
impl Device for CtrlBus {
    async fn device(&self) -> PortResult<DeviceView> {
        let proxy = &self.proxy;
        Ok(DeviceView {
            name: proxy.device_name().await.map_err(port_error)?,
            product: proxy.product().await.map_err(port_error)?,
            variant: proxy.variant().await.map_err(port_error)?,
            version: proxy.version().await.map_err(port_error)?,
            has_display: proxy.has_display().await.map_err(port_error)?,
            api_version: API_VERSION,
        })
    }

    async fn set_name(&self, name: &str) -> PortResult<()> {
        self.proxy.set_device_name(name).await.map_err(port_error)
    }

    async fn power(&self) -> PortResult<PowerView> {
        let mode = match self.proxy.mode().await.map_err(port_error)?.as_str() {
            mode::ACTIVE => Mode::Active,
            mode::STANDBY => Mode::Standby,
            _ => Mode::Starting,
        };
        Ok(PowerView { mode })
    }

    async fn set_power(&self, target: &Mode) -> PortResult<()> {
        let value = match target {
            Mode::Active => mode::ACTIVE,
            Mode::Standby => mode::STANDBY,
            Mode::Starting => return Err(PortError::Invalid("not a target mode".into())),
        };
        self.proxy.set_mode(value).await.map_err(port_error)
    }

    async fn presets(&self) -> PortResult<Vec<PresetView>> {
        Ok(self
            .proxy
            .presets()
            .await
            .map_err(port_error)?
            .into_iter()
            .map(preset_view)
            .collect())
    }

    async fn assign_preset(
        &self,
        slot: u8,
        source_id: &str,
        item_id: &str,
        title: &str,
        subtitle: &str,
    ) -> PortResult<()> {
        self.proxy
            .assign_preset(slot, source_id, item_id, title, subtitle)
            .await
            .map_err(port_error)
    }

    async fn clear_preset(&self, slot: u8) -> PortResult<()> {
        self.proxy.clear_preset(slot).await.map_err(port_error)
    }

    async fn activate_preset(&self, slot: u8) -> PortResult<()> {
        self.proxy.activate_preset(slot).await.map_err(port_error)
    }

    async fn bluetooth(&self) -> PortResult<BluetoothView> {
        Ok(BluetoothView {
            pairing: self.proxy.bluetooth_pairing().await.map_err(port_error)?,
        })
    }

    async fn wifi(&self) -> PortResult<WifiView> {
        let status = self.proxy.wifi().await.map_err(port_error)?;
        Ok(WifiView {
            state: match status.state.as_str() {
                wifi::CONNECTED => WifiState::Connected,
                wifi::CONNECTING => WifiState::Connecting,
                wifi::DISCONNECTED => WifiState::Disconnected,
                _ => WifiState::Unavailable,
            },
            ssid: non_empty(status.ssid),
            address: non_empty(status.address),
            country: non_empty(status.country),
        })
    }

    async fn wifi_networks(&self) -> PortResult<Vec<WifiNetworkView>> {
        Ok(self
            .proxy
            .scan_wifi()
            .await
            .map_err(port_error)?
            .into_iter()
            .map(|network| WifiNetworkView {
                ssid: network.ssid,
                signal: (network.signal != 0).then_some(network.signal),
                security: network.security,
                saved: network.saved,
            })
            .collect())
    }

    async fn join_wifi(&self, ssid: &str, password: &str, hidden: bool) -> PortResult<()> {
        self.proxy
            .join_wifi(ssid, password, hidden)
            .await
            .map_err(port_error)
    }

    async fn forget_wifi(&self, ssid: &str) -> PortResult<()> {
        self.proxy.forget_wifi(ssid).await.map_err(port_error)
    }

    async fn set_wifi_country(&self, country: &str) -> PortResult<()> {
        self.proxy
            .set_wifi_country(country)
            .await
            .map_err(port_error)
    }

    async fn open_bluetooth_pairing(&self) -> PortResult<()> {
        self.proxy
            .open_bluetooth_pairing()
            .await
            .map_err(port_error)
    }

    async fn request_confirmation(&self, id: &str, name: &str, code: &str) -> PortResult<()> {
        self.proxy
            .request_confirmation(id, name, code)
            .await
            .map_err(port_error)
    }

    async fn cancel_confirmation(&self, id: &str) -> PortResult<()> {
        self.proxy.cancel_confirmation(id).await.map_err(port_error)
    }

    fn confirmations(&self) -> broadcast::Receiver<(String, Outcome)> {
        self.answers.subscribe()
    }

    fn changes(&self) -> broadcast::Receiver<&'static str> {
        self.changed.subscribe()
    }
}

// --- Batahola -----------------------------------------------------------

#[derive(Debug)]
pub struct BataholaBus {
    proxy: batahola_ipc::proxy::ControlProxy<'static>,
    /// Last reported position, in ms; `u64::MAX` for none.
    position_ms: Arc<AtomicU64>,
    changed: broadcast::Sender<&'static str>,
}

const NO_POSITION: u64 = u64::MAX;

fn batahola_resources(property: &str) -> &'static [&'static str] {
    match property {
        "Volume" | "Muted" => &["volume"],
        "Bass" => &["sound"],
        "Status" | "Metadata" => &["playback"],
        "ActiveSource" => &["playback", "sources"],
        _ => &[],
    }
}

impl BataholaBus {
    pub async fn new(connection: &Connection) -> zbus::Result<Arc<Self>> {
        let proxy = batahola_ipc::proxy::ControlProxy::builder(connection)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await?;
        let bus = Arc::new(Self {
            proxy,
            position_ms: Arc::new(AtomicU64::new(NO_POSITION)),
            changed: broadcast::channel(64).0,
        });
        tokio::spawn(watch_properties(
            connection.clone(),
            batahola_ipc::names::DAEMON_BUS_NAME,
            batahola_ipc::names::DAEMON_OBJECT_PATH,
            batahola_ipc::names::CONTROL_INTERFACE,
            batahola_resources,
            &["playback", "volume", "sound", "sources"],
            bus.changed.clone(),
        ));
        let mut sources = bus.proxy.receive_sources_changed().await?;
        let changed = bus.changed.clone();
        tokio::spawn(async move {
            while sources.next().await.is_some() {
                let _ = changed.send("sources");
            }
        });
        let mut positions = bus.proxy.receive_position_changed().await?;
        let changed = bus.changed.clone();
        let position = Arc::clone(&bus.position_ms);
        tokio::spawn(async move {
            while let Some(signal) = positions.next().await {
                if let Ok(args) = signal.args() {
                    position.store(*args.position_us() / 1000, Ordering::Relaxed);
                    let _ = changed.send("playback");
                }
            }
        });
        Ok(bus)
    }
}

fn status(value: u8) -> PlaybackStatus {
    match value {
        1 => PlaybackStatus::Playing,
        2 => PlaybackStatus::Paused,
        3 => PlaybackStatus::Buffering,
        _ => PlaybackStatus::Stopped,
    }
}

fn millis(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn item_view(map: &batahola_ipc::metadata::MetadataMap) -> ItemView {
    let track = metadata::decode(map);
    let id = track.id.as_ref().map(ToString::to_string);
    ItemView {
        title: track
            .title
            .clone()
            .or_else(|| track.album.clone())
            .or_else(|| id.clone())
            .unwrap_or_default(),
        subtitle: track
            .artist
            .clone()
            .or_else(|| track.comment.clone())
            .or_else(|| track.genre.clone()),
        artwork_url: track.artwork_uri.clone(),
        container_path: track.container_path.clone(),
        url: track.url.clone(),
        writable: track.writable,
        id,
    }
}

fn edit_map(edit: &ItemEdit) -> batahola_ipc::metadata::MetadataMap {
    metadata::encode(&batahola_core::TrackMetadata {
        id: edit.item_id.clone().map(batahola_core::TrackId::new),
        title: edit.title.clone(),
        url: edit.url.clone(),
        ..batahola_core::TrackMetadata::default()
    })
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn level(volume: f64) -> u8 {
    (volume.clamp(0.0, 1.0) * 100.0).round() as u8
}

#[async_trait]
impl Player for BataholaBus {
    async fn playback(&self) -> PortResult<PlaybackView> {
        let proxy = &self.proxy;
        let track = metadata::decode(&proxy.metadata().await.map_err(port_error)?);
        let source = non_empty(proxy.active_source().await.map_err(port_error)?);
        let position = self.position_ms.load(Ordering::Relaxed);
        Ok(PlaybackView {
            status: status(proxy.status().await.map_err(port_error)?),
            source,
            track: TrackView {
                title: track.title.clone(),
                artist: track.artist.clone(),
                album: track.album.clone(),
                artwork_url: track.artwork_uri.clone(),
                duration_ms: track.duration.map(millis),
                live: track.is_live(),
            },
            position_ms: (position != NO_POSITION).then_some(position),
        })
    }

    async fn transport(&self, action: Transport) -> PortResult<()> {
        let proxy = &self.proxy;
        match action {
            Transport::Play => proxy.play().await,
            Transport::Pause => proxy.pause().await,
            Transport::Stop => proxy.stop().await,
            Transport::Next => proxy.next().await,
            Transport::Previous => proxy.previous().await,
        }
        .map_err(port_error)
    }

    async fn seek(&self, position_ms: u64) -> PortResult<()> {
        self.proxy
            .seek(position_ms.saturating_mul(1000))
            .await
            .map_err(port_error)
    }

    async fn volume(&self) -> PortResult<VolumeView> {
        Ok(VolumeView {
            level: level(self.proxy.volume().await.map_err(port_error)?),
            muted: self.proxy.muted().await.map_err(port_error)?,
        })
    }

    async fn set_volume(&self, level: Option<u8>, muted: Option<bool>) -> PortResult<()> {
        if let Some(level) = level {
            self.proxy
                .set_volume(f64::from(level.min(100)) / 100.0)
                .await
                .map_err(port_error)?;
        }
        if let Some(muted) = muted {
            self.proxy.set_muted(muted).await.map_err(port_error)?;
        }
        Ok(())
    }

    async fn sound(&self) -> PortResult<SoundView> {
        Ok(SoundView {
            bass: self.proxy.bass().await.map_err(port_error)?,
        })
    }

    async fn set_bass(&self, bass: i32) -> PortResult<()> {
        self.proxy.set_bass(bass).await.map_err(port_error)
    }

    async fn sources(&self) -> PortResult<Vec<SourceView>> {
        let active = self.proxy.active_source().await.map_err(port_error)?;
        Ok(self
            .proxy
            .list_sources()
            .await
            .map_err(port_error)?
            .into_iter()
            .map(|source| {
                let capabilities = SourceCapabilities::from_bits_truncate(source.capabilities);
                SourceView {
                    active: source.id == active,
                    browsable: capabilities.contains(SourceCapabilities::BROWSE),
                    searchable: capabilities.contains(SourceCapabilities::SEARCH),
                    editable: capabilities.contains(SourceCapabilities::EDITABLE),
                    connected: !capabilities.contains(SourceCapabilities::DISCONNECTED),
                    name: source.display_name,
                    id: source.id,
                }
            })
            .collect())
    }

    async fn activate_source(&self, id: &str) -> PortResult<()> {
        self.proxy.activate_source(id).await.map_err(port_error)
    }

    async fn browse(&self, id: &str, path: &str) -> PortResult<Vec<ItemView>> {
        Ok(self
            .proxy
            .browse(id, path)
            .await
            .map_err(port_error)?
            .iter()
            .map(item_view)
            .collect())
    }

    async fn search(&self, id: &str, query: &str, limit: u32) -> PortResult<Vec<ItemView>> {
        Ok(self
            .proxy
            .search(id, query, limit)
            .await
            .map_err(port_error)?
            .iter()
            .map(item_view)
            .collect())
    }

    async fn add_item(&self, id: &str, path: &str, item: &ItemEdit) -> PortResult<String> {
        self.proxy
            .add_item(id, path, edit_map(item))
            .await
            .map_err(port_error)
    }

    async fn update_item(
        &self,
        id: &str,
        path: &str,
        item_id: &str,
        changes: &ItemEdit,
    ) -> PortResult<()> {
        self.proxy
            .update_item(id, path, item_id, edit_map(changes))
            .await
            .map_err(port_error)
    }

    async fn remove_item(&self, id: &str, path: &str, item_id: &str) -> PortResult<()> {
        self.proxy
            .remove_item(id, path, item_id)
            .await
            .map_err(port_error)
    }

    async fn play_item(&self, id: &str, item_id: &str) -> PortResult<()> {
        self.proxy
            .activate_source_item(id, item_id)
            .await
            .map_err(port_error)
    }

    fn changes(&self) -> broadcast::Receiver<&'static str> {
        self.changed.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_errors_map_onto_api_errors() {
        let method = |name: &str| {
            zbus::Error::MethodError(
                zbus::names::OwnedErrorName::try_from(name.to_owned()).unwrap(),
                Some("why".into()),
                zbus::message::Message::method_call("/", "x")
                    .build(&())
                    .unwrap(),
            )
        };
        assert_eq!(
            port_error(method("org.libretouch.Error.Busy")),
            PortError::Busy
        );
        assert_eq!(
            port_error(method("org.freedesktop.DBus.Error.ServiceUnknown")),
            PortError::Unavailable("why".into())
        );
        assert_eq!(
            port_error(method("org.freedesktop.DBus.Error.UnknownObject")),
            PortError::NotFound
        );
        assert!(matches!(
            port_error(method("org.example.Other")),
            PortError::Failed(_)
        ));
        assert_eq!(
            port_error(zbus::Error::FDO(Box::new(fdo::Error::InvalidArgs(
                "bad".into()
            )))),
            PortError::Invalid("bad".into())
        );
    }

    #[test]
    fn volume_is_reported_in_whole_percent() {
        assert_eq!(level(0.305), 31);
        assert_eq!(level(1.5), 100);
        assert_eq!(level(-1.0), 0);
    }
}
