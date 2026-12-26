//! The host name that belongs to the device name.
//!
//! It is what a router lists the device as (DHCP) and what its announcement on
//! the network says (mDNS). This daemon may not change the host name; it leaves
//! the wanted one in its state directory, from where
//! `libretouch-hostname.service` applies it.

use std::fs;
use std::io;
use std::path::Path;

pub const FILE: &str = "hostname";

/// A label may have 63 characters. This leaves room for the number that
/// systemd-resolved appends when two devices have the same name.
const MAX_LENGTH: usize = 56;

/// What a device is called whose name has nothing a host name can have.
const FALLBACK: &str = "libretouch";

/// Turn a device name such as `Küche (oben)` into a host name, `kueche-oben`.
pub fn from_device_name(name: &str) -> String {
    let mut host = String::new();
    for character in name.chars().flat_map(char::to_lowercase) {
        match character {
            'a'..='z' | '0'..='9' => host.push(character),
            'ä' | 'æ' => host.push_str("ae"),
            'ö' | 'ø' | 'œ' => host.push_str("oe"),
            'ü' => host.push_str("ue"),
            'ß' => host.push_str("ss"),
            'à' | 'á' | 'â' | 'ã' | 'å' => host.push('a'),
            'ç' => host.push('c'),
            'è' | 'é' | 'ê' | 'ë' => host.push('e'),
            'ì' | 'í' | 'î' | 'ï' => host.push('i'),
            'ñ' => host.push('n'),
            'ò' | 'ó' | 'ô' | 'õ' => host.push('o'),
            'ù' | 'ú' | 'û' => host.push('u'),
            // Not part of a word's sound: "Anna's" is "annas".
            '\'' | '’' => {}
            _ if host.ends_with('-') || host.is_empty() => {}
            _ => host.push('-'),
        }
    }
    host.truncate(MAX_LENGTH);
    let host = host.trim_end_matches('-');
    if host.is_empty() { FALLBACK } else { host }.to_owned()
}

/// Leave the host name for a device name and, on a second line, the device name
/// itself, if they are not there already. A device that was not given a name
/// keeps the host name of its image.
pub fn leave(data_dir: &Path, device_name: Option<&str>) -> io::Result<()> {
    let Some(name) = device_name else {
        return Ok(());
    };
    let one_line = name.replace(char::is_control, " ");
    let wanted = format!("{}\n{one_line}\n", from_device_name(name));
    let destination = data_dir.join(FILE);
    if fs::read_to_string(&destination).is_ok_and(|current| current == wanted) {
        return Ok(());
    }
    let temporary = data_dir.join(".hostname.tmp");
    fs::write(&temporary, wanted)?;
    fs::File::open(&temporary)?.sync_all()?;
    fs::rename(&temporary, destination)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names_become_valid_host_names() {
        for (name, host) in [
            ("spotty-f5", "spotty-f5"),
            ("Küche (oben)", "kueche-oben"),
            ("  Living   Room #2 ", "living-room-2"),
            ("Anna's Café", "annas-cafe"),
            ("GROSSE STRAßE", "grosse-strasse"),
            ("-x-", "x"),
            ("居間", "libretouch"),
            ("🎵", "libretouch"),
            ("a.b/c\nd", "a-b-c-d"),
        ] {
            assert_eq!(from_device_name(name), host, "{name}");
        }
        let long = from_device_name(&"ab ".repeat(30));
        assert!(long.len() <= MAX_LENGTH && !long.ends_with('-'), "{long}");
    }

    #[test]
    fn the_file_is_written_only_for_a_new_name() {
        let directory =
            std::env::temp_dir().join(format!("libretouch-hostname-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let file = directory.join(FILE);

        leave(&directory, None).unwrap();
        assert!(!file.exists());

        leave(&directory, Some("Kitchen")).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "kitchen\nKitchen\n");
        let written = fs::metadata(&file).unwrap().modified().unwrap();

        // Another preset, say, must not reconfigure the network.
        leave(&directory, Some("Kitchen")).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), written);

        leave(&directory, Some("Küche\n1")).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "kueche-1\nKüche 1\n");
        fs::remove_dir_all(directory).unwrap();
    }
}
