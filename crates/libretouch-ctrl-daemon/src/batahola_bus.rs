//! libretouch-ctrl's own client side of Batahola's `org.batahola.Control1`.
//!
//! Declared here instead of taken from `batahola-ipc`, so that only the bus
//! protocol couples the two repositories. `batahola-ipc` exposes zbus types —
//! its generated proxies and the `OwnedVariant` metadata map — and building
//! against them would force libretouch-ctrl onto whatever zbus release
//! Batahola uses. Only plain data comes from Batahola, through
//! `batahola-core`, which does not depend on zbus.
//!
//! The declarations must match Batahola's `crates/batahola-ipc/src/`
//! (`names.rs`, `proxy.rs`, `wire.rs` and `metadata.rs`). Only the part of
//! `Control1` this daemon uses is declared; D-Bus does not require a client to
//! know every member of an interface. The tests pin the wire signatures, so a
//! drift in a struct shows up here rather than as a failed call on the device.

use std::collections::HashMap;
use std::time::Duration;

use batahola_core::{SourceId, TrackId, TrackMetadata};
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
const KEY_ALBUM_ARTIST: &str = "xesam:albumArtist";
const KEY_TRACK_NUMBER: &str = "xesam:trackNumber";
const KEY_DISC_NUMBER: &str = "xesam:discNumber";
const KEY_GENRE: &str = "xesam:genre";
const KEY_YEAR: &str = "xesam:contentCreated";
const KEY_SOURCE_ID: &str = "batahola:sourceId";
const KEY_CONTAINER_PATH: &str = "batahola:containerPath";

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

fn get_u32(map: &MetadataMap, key: &str) -> Option<u32> {
    let value = map.get(key)?.try_clone().ok()?;
    u32::try_from(value).ok()
}

/// Decode metadata received over the bus.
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
        source: get_string(map, KEY_SOURCE_ID).map(SourceId::new),
        id: get_string(map, KEY_TRACK_ID).map(TrackId::new),
        title: get_string(map, KEY_TITLE),
        artist: get_string(map, KEY_ARTIST),
        album: get_string(map, KEY_ALBUM),
        album_artist: get_string(map, KEY_ALBUM_ARTIST),
        track_number: get_u32(map, KEY_TRACK_NUMBER),
        disc_number: get_u32(map, KEY_DISC_NUMBER),
        year: get_u32(map, KEY_YEAR),
        genre: get_string(map, KEY_GENRE),
        duration,
        artwork_uri: get_string(map, KEY_ART_URL),
        container_path: get_string(map, KEY_CONTAINER_PATH),
        // Only browse results carry the rest, and nothing here browses.
        ..TrackMetadata::default()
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

    #[test]
    fn full_metadata_is_decoded() {
        let map = MetadataMap::from([
            (KEY_SOURCE_ID.into(), entry(Variant::from("radio"))),
            (KEY_TRACK_ID.into(), entry(Variant::from("station-1"))),
            (KEY_TITLE.into(), entry(Variant::from("Title"))),
            (KEY_ARTIST.into(), entry(Variant::from("Artist"))),
            (KEY_ALBUM.into(), entry(Variant::from("Album"))),
            (
                KEY_ALBUM_ARTIST.into(),
                entry(Variant::from("Album Artist")),
            ),
            (KEY_TRACK_NUMBER.into(), entry(Variant::from(3_u32))),
            (KEY_DISC_NUMBER.into(), entry(Variant::from(1_u32))),
            (KEY_YEAR.into(), entry(Variant::from(1999_u32))),
            (KEY_GENRE.into(), entry(Variant::from("Jazz"))),
            (KEY_LENGTH.into(), entry(Variant::from(90_000_000_i64))),
            (
                KEY_ART_URL.into(),
                entry(Variant::from("https://example.org/a.jpg")),
            ),
            (
                KEY_CONTAINER_PATH.into(),
                entry(Variant::from("stations/jazz")),
            ),
        ]);

        let decoded = decode_metadata(&map);

        assert_eq!(decoded.source, Some(SourceId::new("radio")));
        assert_eq!(decoded.id, Some(TrackId::new("station-1")));
        assert_eq!(decoded.title.as_deref(), Some("Title"));
        assert_eq!(decoded.artist.as_deref(), Some("Artist"));
        assert_eq!(decoded.album.as_deref(), Some("Album"));
        assert_eq!(decoded.album_artist.as_deref(), Some("Album Artist"));
        assert_eq!(decoded.track_number, Some(3));
        assert_eq!(decoded.disc_number, Some(1));
        assert_eq!(decoded.year, Some(1999));
        assert_eq!(decoded.genre.as_deref(), Some("Jazz"));
        assert_eq!(decoded.duration, Some(Duration::from_secs(90)));
        assert_eq!(
            decoded.artwork_uri.as_deref(),
            Some("https://example.org/a.jpg")
        );
        assert_eq!(decoded.container_path.as_deref(), Some("stations/jazz"));
    }

    #[test]
    fn empty_map_decodes_to_empty_metadata() {
        assert_eq!(
            decode_metadata(&MetadataMap::new()),
            TrackMetadata::default()
        );
    }

    #[test]
    fn empty_strings_wrong_types_and_unknown_keys_are_skipped() {
        let map = MetadataMap::from([
            (KEY_TITLE.into(), entry(Variant::from(""))),
            (KEY_ARTIST.into(), entry(Variant::from(42_u32))),
            (KEY_TRACK_NUMBER.into(), entry(Variant::from(true))),
            ("vendor:unknown".into(), entry(Variant::from("ignored"))),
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
