//! libretouch-ctrl's own client side of Batahola's `org.batahola.Control1`.
//!
//! Declared here instead of taken from `batahola-ipc`, so that only the bus
//! protocol couples the two repositories. `batahola-ipc` exposes zbus types —
//! its generated proxies and the `OwnedVariant` metadata map — and building
//! against them would force libretouch-ctrl onto whatever zbus release
//! Batahola uses. Nothing else from Batahola is compiled in either: the
//! status and activation-cause codes and the metadata keys are decoded here,
//! straight into libretouch-ctrl's own types, so this repository builds on
//! its own.
//!
//! The declarations must match Batahola's protocol: `crates/batahola-ipc/src/`
//! (`names.rs`, `proxy.rs`, `wire.rs`, `metadata.rs`) and the `u8` codes of
//! `PlaybackStatus` and `ActivationCause` in `crates/batahola-core/src/`. Only
//! the part of `Control1` this daemon uses is declared; D-Bus does not
//! require a client to know every member of an interface. The tests pin the
//! wire signatures and the codes, so a drift shows up here rather than as a
//! failed call or a wrong state on the device.

use std::collections::HashMap;
use std::time::Duration;

use libretouch_ctrl_core::{PlaybackStatus, TrackMetadata};
use serde::{Deserialize, Serialize};
use zbus::{OwnedVariant, Type};

/// Bus name owned by the Batahola daemon.
pub const DAEMON_BUS_NAME: &str = "org.batahola.Daemon";

/// Object the daemon exports `Control1` on.
#[cfg(test)]
pub const DAEMON_OBJECT_PATH: &str = "/org/batahola/Daemon";

/// Track metadata as it travels over the bus: MPRIS-style keys in an `a{sv}`.
pub type MetadataMap = HashMap<String, OwnedVariant>;

const KEY_TRACK_ID: &str = "mpris:trackid";
const KEY_LENGTH: &str = "mpris:length";
const KEY_ART_URL: &str = "mpris:artUrl";
const KEY_TITLE: &str = "xesam:title";
const KEY_ARTIST: &str = "xesam:artist";
const KEY_ALBUM: &str = "xesam:album";
const KEY_STATION: &str = "batahola:station";

/// Why a source took the audio path, as carried by `SourceActivated`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActivationCause {
    /// A person chose the source.
    UserSelected,
    /// The source started on its own, e.g. a phone began playing.
    PluginInitiated,
}

impl ActivationCause {
    /// Decode the wire code. Unknown values count as plugin-initiated, the
    /// direction Batahola treats as conservative too.
    #[must_use]
    pub const fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::UserSelected,
            _ => Self::PluginInitiated,
        }
    }

    #[cfg(test)]
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::UserSelected => 0,
            Self::PluginInitiated => 1,
        }
    }
}

/// Decode the `Status` property. Unknown values read as stopped.
#[must_use]
pub const fn decode_status(value: u8) -> PlaybackStatus {
    match value {
        1 => PlaybackStatus::Playing,
        2 => PlaybackStatus::Paused,
        3 => PlaybackStatus::Buffering,
        _ => PlaybackStatus::Stopped,
    }
}

/// One source as advertised by the daemon (`ListSources`, `SourcesChanged`).
///
/// Only `id` is used here, but the whole struct has to be declared for the
/// wire signature to match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SourceDescriptor {
    pub id: String,
    pub display_name: String,
    pub capabilities: u32,
    pub format: StreamFormatWire,
    pub icon_name: String,
    pub default_mix: u8,
}

/// The stream format of a source, flattened for the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct StreamFormatWire {
    pub rate: u32,
    pub channels: u16,
    pub sample_format: u8,
    pub clock: ClockWire,
}

/// The clock class of a source, flattened for the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ClockWire {
    pub kind: u8,
    pub shares_mclk: bool,
}

/// Transport control, exported by the Batahola daemon.
#[zbus::proxy(
    interface = "org.batahola.Control1",
    default_service = "org.batahola.Daemon",
    default_path = "/org/batahola/Daemon"
)]
pub trait Control {
    fn play(&self) -> zbus::Result<()>;
    fn pause(&self) -> zbus::Result<()>;
    fn next(&self) -> zbus::Result<()>;
    fn previous(&self) -> zbus::Result<()>;
    fn activate_source(&self, source_id: &str) -> zbus::Result<()>;
    fn activate_source_item(&self, source_id: &str, item_id: &str) -> zbus::Result<()>;
    fn suspend(&self) -> zbus::Result<()>;
    fn resume(&self) -> zbus::Result<()>;
    fn list_sources(&self) -> zbus::Result<Vec<SourceDescriptor>>;

    #[zbus(property)]
    fn suspended(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn volume(&self) -> zbus::Result<f64>;
    #[zbus(property)]
    fn set_volume(&self, volume: f64) -> zbus::Result<()>;
    #[zbus(property)]
    fn muted(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn set_muted(&self, muted: bool) -> zbus::Result<()>;
    #[zbus(property)]
    fn set_max_volume(&self, max: f64) -> zbus::Result<()>;
    #[zbus(property)]
    fn status(&self) -> zbus::Result<u8>;
    #[zbus(property)]
    fn active_source(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn metadata(&self) -> zbus::Result<MetadataMap>;

    #[zbus(signal)]
    fn sources_changed(&self, sources: Vec<SourceDescriptor>) -> zbus::Result<()>;
    #[zbus(signal)]
    fn source_activated(&self, source_id: &str, cause: u8) -> zbus::Result<()>;
    #[zbus(signal)]
    fn position_changed(&self, position_us: u64) -> zbus::Result<()>;
}

fn get_string(map: &MetadataMap, key: &str) -> Option<String> {
    let value = map.get(key)?;
    String::try_from(value.try_clone().ok()?)
        .ok()
        .filter(|text| !text.is_empty())
}

/// Decode metadata received over the bus, keeping what the device shows.
///
/// Never fails: wrongly typed and unknown entries are skipped, as Batahola's
/// own decoder does.
#[must_use]
pub fn decode_metadata(map: &MetadataMap) -> TrackMetadata {
    let duration = map
        .get(KEY_LENGTH)
        .and_then(|value| value.try_clone().ok())
        .and_then(|value| i64::try_from(value).ok())
        .filter(|micros| *micros > 0)
        .map(|micros| Duration::from_micros(micros.unsigned_abs()));

    TrackMetadata {
        title: get_string(map, KEY_TITLE),
        artist: get_string(map, KEY_ARTIST),
        album: get_string(map, KEY_ALBUM),
        station: get_string(map, KEY_STATION),
        art_url: get_string(map, KEY_ART_URL),
        duration,
        track_id: get_string(map, KEY_TRACK_ID),
    }
}

#[cfg(test)]
mod tests {
    use zbus::Variant;

    use super::*;

    fn entry(value: Variant<'_>) -> OwnedVariant {
        OwnedVariant::try_from(value).unwrap()
    }

    /// The signatures Batahola's `batahola-ipc` puts on the bus. A mismatch
    /// makes every `ListSources` reply and `SourcesChanged` signal fail to
    /// decode.
    #[test]
    fn wire_signatures_match_batahola() {
        assert_eq!(SourceDescriptor::SIGNATURE.to_string(), "(ssu(uqy(yb))sy)");
        assert_eq!(MetadataMap::SIGNATURE.to_string(), "a{sv}");
    }

    /// Batahola's `PlaybackStatus::as_u8` and `ActivationCause::as_u8`.
    #[test]
    fn codes_match_batahola() {
        assert_eq!(decode_status(0), PlaybackStatus::Stopped);
        assert_eq!(decode_status(1), PlaybackStatus::Playing);
        assert_eq!(decode_status(2), PlaybackStatus::Paused);
        assert_eq!(decode_status(3), PlaybackStatus::Buffering);
        assert_eq!(decode_status(200), PlaybackStatus::Stopped);

        assert_eq!(ActivationCause::from_u8(0), ActivationCause::UserSelected);
        assert_eq!(
            ActivationCause::from_u8(1),
            ActivationCause::PluginInitiated
        );
        assert_eq!(
            ActivationCause::from_u8(9),
            ActivationCause::PluginInitiated
        );
        for cause in [
            ActivationCause::UserSelected,
            ActivationCause::PluginInitiated,
        ] {
            assert_eq!(ActivationCause::from_u8(cause.as_u8()), cause);
        }
    }

    #[test]
    fn displayed_metadata_is_decoded() {
        let map = MetadataMap::from([
            (KEY_TRACK_ID.into(), entry(Variant::from("station-1"))),
            (KEY_TITLE.into(), entry(Variant::from("Title"))),
            (KEY_ARTIST.into(), entry(Variant::from("Artist"))),
            (KEY_ALBUM.into(), entry(Variant::from("Album"))),
            (KEY_STATION.into(), entry(Variant::from("Station"))),
            (KEY_LENGTH.into(), entry(Variant::from(90_000_000_i64))),
            (
                KEY_ART_URL.into(),
                entry(Variant::from("https://example.org/a.jpg")),
            ),
            // Batahola sends more than the device shows; extra keys are fine.
            ("xesam:genre".into(), entry(Variant::from("Jazz"))),
        ]);

        assert_eq!(
            decode_metadata(&map),
            TrackMetadata {
                title: Some("Title".into()),
                artist: Some("Artist".into()),
                album: Some("Album".into()),
                station: Some("Station".into()),
                art_url: Some("https://example.org/a.jpg".into()),
                duration: Some(Duration::from_secs(90)),
                track_id: Some("station-1".into()),
            }
        );
    }

    #[test]
    fn empty_map_decodes_to_empty_metadata() {
        assert_eq!(
            decode_metadata(&MetadataMap::new()),
            TrackMetadata::default()
        );
    }

    #[test]
    fn empty_strings_and_wrong_types_are_skipped() {
        let map = MetadataMap::from([
            (KEY_TITLE.into(), entry(Variant::from(""))),
            (KEY_ARTIST.into(), entry(Variant::from(42_u32))),
            (KEY_LENGTH.into(), entry(Variant::from("long"))),
        ]);

        assert_eq!(decode_metadata(&map), TrackMetadata::default());
    }

    #[test]
    fn nonpositive_length_means_no_duration() {
        for micros in [0_i64, -1] {
            let map = MetadataMap::from([(KEY_LENGTH.into(), entry(Variant::from(micros)))]);
            assert_eq!(decode_metadata(&map).duration, None);
        }
    }
}
