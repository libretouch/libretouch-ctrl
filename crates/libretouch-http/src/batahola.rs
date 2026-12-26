//! The client side of Batahola's `org.batahola.Control1`.
//!
//! Declared here instead of taken from Batahola's crates, for the reasons
//! given in libretouch-ctrl's `batahola_bus.rs`: only the bus protocol couples
//! the repositories. The declarations must match `names.rs`, `proxy.rs`,
//! `wire.rs` and `metadata.rs` in Batahola's `crates/batahola-ipc/src/`, and
//! the capability bits `capability.rs` in `crates/batahola-core/src/`. Only
//! what the API uses is declared.

use std::collections::HashMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use zbus::{OwnedVariant, Type, Variant};

pub const DAEMON_BUS_NAME: &str = "org.batahola.Daemon";
pub const DAEMON_OBJECT_PATH: &str = "/org/batahola/Daemon";
pub const CONTROL_INTERFACE: &str = "org.batahola.Control1";

/// Capability bits of a source.
pub mod capability {
    pub const NEXT: u32 = 1 << 3;
    pub const PREVIOUS: u32 = 1 << 4;
    pub const SEEK: u32 = 1 << 5;
    pub const BROWSE: u32 = 1 << 6;
    pub const SEARCH: u32 = 1 << 7;
    pub const EDITABLE: u32 = 1 << 15;
    pub const DISCONNECTED: u32 = 1 << 16;
}

/// MPRIS-style metadata, as Batahola sends it.
pub type MetadataMap = HashMap<String, OwnedVariant>;

/// One source (`ListSources`). All fields are needed for the signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SourceDescriptor {
    pub id: String,
    pub display_name: String,
    pub capabilities: u32,
    pub format: StreamFormatWire,
    pub icon_name: String,
    pub default_mix: u8,
}

impl SourceDescriptor {
    pub const fn can(&self, capability: u32) -> bool {
        self.capabilities & capability != 0
    }
}

/// The stream format of a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct StreamFormatWire {
    pub rate: u32,
    pub channels: u16,
    pub sample_format: u8,
    pub clock: ClockWire,
}

/// The clock class of a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ClockWire {
    pub kind: u8,
    pub shares_mclk: bool,
}

const KEY_ID: &str = "mpris:trackid";
const KEY_LENGTH: &str = "mpris:length";
const KEY_ART_URL: &str = "mpris:artUrl";
const KEY_TITLE: &str = "xesam:title";
const KEY_ARTIST: &str = "xesam:artist";
const KEY_ALBUM: &str = "xesam:album";
const KEY_STATION: &str = "batahola:station";
const KEY_GENRE: &str = "xesam:genre";
const KEY_COMMENT: &str = "xesam:comment";
const KEY_URL: &str = "xesam:url";
const KEY_CONTAINER_PATH: &str = "batahola:containerPath";
const KEY_WRITABLE: &str = "batahola:writable";

/// A track, or an entry of a list. Empty strings count as absent.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Item {
    pub id: Option<String>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub station: Option<String>,
    pub genre: Option<String>,
    pub comment: Option<String>,
    pub artwork_url: Option<String>,
    pub url: Option<String>,
    pub container_path: Option<String>,
    pub writable: bool,
    /// Absent for a live stream.
    pub duration: Option<Duration>,
}

pub fn decode(map: &MetadataMap) -> Item {
    let get = |key: &str| map.get(key).and_then(|value| value.try_clone().ok());
    let text = |key: &str| {
        get(key)
            .and_then(|value| String::try_from(value).ok())
            .filter(|text| !text.is_empty())
    };
    Item {
        id: text(KEY_ID),
        title: text(KEY_TITLE),
        artist: text(KEY_ARTIST),
        album: text(KEY_ALBUM),
        station: text(KEY_STATION),
        genre: text(KEY_GENRE),
        comment: text(KEY_COMMENT),
        artwork_url: text(KEY_ART_URL),
        url: text(KEY_URL),
        container_path: text(KEY_CONTAINER_PATH),
        writable: get(KEY_WRITABLE).is_some_and(|value| bool::try_from(value).unwrap_or(false)),
        // In microseconds, as in MPRIS.
        duration: get(KEY_LENGTH)
            .and_then(|value| i64::try_from(value).ok())
            .and_then(|micros| u64::try_from(micros).ok())
            .filter(|micros| *micros > 0)
            .map(Duration::from_micros),
    }
}

/// The fields of an item that a client can set. Empty ones are left out.
pub fn encode_edit(id: Option<&str>, title: Option<&str>, url: Option<&str>) -> MetadataMap {
    [(KEY_ID, id), (KEY_TITLE, title), (KEY_URL, url)]
        .into_iter()
        .filter_map(|(key, value)| {
            let value = value.filter(|text| !text.is_empty())?;
            let value = OwnedVariant::try_from(Variant::from(value)).ok()?;
            Some((key.to_owned(), value))
        })
        .collect()
}

#[zbus::proxy(
    interface = "org.batahola.Control1",
    default_service = "org.batahola.Daemon",
    default_path = "/org/batahola/Daemon"
)]
pub trait Control {
    fn play(&self) -> zbus::Result<()>;
    fn pause(&self) -> zbus::Result<()>;
    fn stop(&self) -> zbus::Result<()>;
    fn next(&self) -> zbus::Result<()>;
    fn previous(&self) -> zbus::Result<()>;
    fn seek(&self, position_us: u64) -> zbus::Result<()>;
    fn activate_source(&self, source_id: &str) -> zbus::Result<()>;
    fn activate_source_item(&self, source_id: &str, item_id: &str) -> zbus::Result<()>;
    fn list_sources(&self) -> zbus::Result<Vec<SourceDescriptor>>;
    fn browse(&self, source_id: &str, path: &str) -> zbus::Result<Vec<MetadataMap>>;
    fn search(&self, source_id: &str, query: &str, limit: u32) -> zbus::Result<Vec<MetadataMap>>;
    fn add_item(&self, source_id: &str, path: &str, item: MetadataMap) -> zbus::Result<String>;
    fn update_item(
        &self,
        source_id: &str,
        path: &str,
        item_id: &str,
        changes: MetadataMap,
    ) -> zbus::Result<()>;
    fn remove_item(&self, source_id: &str, path: &str, item_id: &str) -> zbus::Result<()>;

    #[zbus(property)]
    fn volume(&self) -> zbus::Result<f64>;
    #[zbus(property)]
    fn set_volume(&self, volume: f64) -> zbus::Result<()>;
    #[zbus(property)]
    fn muted(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn set_muted(&self, muted: bool) -> zbus::Result<()>;
    #[zbus(property)]
    fn bass(&self) -> zbus::Result<i32>;
    #[zbus(property)]
    fn set_bass(&self, bass: i32) -> zbus::Result<()>;
    #[zbus(property)]
    fn status(&self) -> zbus::Result<u8>;
    #[zbus(property)]
    fn active_source(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn metadata(&self) -> zbus::Result<MetadataMap>;

    #[zbus(signal)]
    fn sources_changed(&self, sources: Vec<SourceDescriptor>) -> zbus::Result<()>;
    #[zbus(signal)]
    fn position_changed(&self, position_us: u64) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_has_the_signature_batahola_sends() {
        assert_eq!(SourceDescriptor::SIGNATURE.to_string(), "(ssu(uqy(yb))sy)");
    }

    #[test]
    fn an_edit_decodes_to_what_was_set() {
        let map = encode_edit(Some("radio:1"), Some("Jazz"), Some(""));
        assert_eq!(map.len(), 2);
        assert_eq!(
            decode(&map),
            Item {
                id: Some("radio:1".into()),
                title: Some("Jazz".into()),
                ..Item::default()
            }
        );
    }

    #[test]
    fn all_keys_are_decoded() {
        let mut map = MetadataMap::new();
        let mut put = |key: &str, value: Variant<'_>| {
            map.insert(key.to_owned(), OwnedVariant::try_from(value).unwrap());
        };
        for key in [
            "mpris:trackid",
            "mpris:artUrl",
            "xesam:title",
            "xesam:artist",
            "xesam:album",
            "batahola:station",
            "xesam:genre",
            "xesam:comment",
            "xesam:url",
            "batahola:containerPath",
        ] {
            put(key, Variant::from(key));
        }
        put("batahola:writable", Variant::from(true));
        put("mpris:length", Variant::from(1_500_000_i64));

        let is = |key: &str| Some(key.to_owned());
        assert_eq!(
            decode(&map),
            Item {
                id: is("mpris:trackid"),
                title: is("xesam:title"),
                artist: is("xesam:artist"),
                album: is("xesam:album"),
                station: is("batahola:station"),
                genre: is("xesam:genre"),
                comment: is("xesam:comment"),
                artwork_url: is("mpris:artUrl"),
                url: is("xesam:url"),
                container_path: is("batahola:containerPath"),
                writable: true,
                duration: Some(Duration::from_millis(1500)),
            }
        );
    }
}
