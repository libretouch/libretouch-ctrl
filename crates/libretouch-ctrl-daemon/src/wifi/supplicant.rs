//! A client of wpa_supplicant's control socket, and the text formats it
//! answers in. The socket rather than its D-Bus interface, because only the
//! socket has Easy Connect.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::net::UnixDatagram;

const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// One datagram socket to wpa_supplicant: either for requests, or, once
/// attached, for its events.
#[derive(Debug)]
pub struct Connection {
    socket: UnixDatagram,
    local: PathBuf,
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.local);
    }
}

impl Connection {
    /// Connect to the control socket `remote`. wpa_supplicant answers to our
    /// own socket's path, so that gets one in `local_dir`.
    pub fn open(remote: &Path, local_dir: &Path) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let local = local_dir.join(format!(
            "wpa-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&local);
        let connection = Self {
            socket: UnixDatagram::bind(&local)?,
            local,
        };
        connection.socket.connect(remote)?;
        Ok(connection)
    }

    /// Connect and subscribe to events.
    pub async fn attach(remote: &Path, local_dir: &Path) -> io::Result<Self> {
        let connection = Self::open(remote, local_dir)?;
        connection.command("ATTACH").await?;
        Ok(connection)
    }

    pub async fn request(&self, command: &str) -> io::Result<String> {
        // A line break would end the command early in some of its parsers.
        if command.contains(['\n', '\r', '\0']) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "control character in a command",
            ));
        }
        self.socket.send(command.as_bytes()).await?;
        let reply = async {
            loop {
                let message = self.receive().await?;
                // An event overtaking the reply.
                if !message.starts_with('<') {
                    return Ok(message);
                }
            }
        };
        tokio::time::timeout(REPLY_TIMEOUT, reply)
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
    }

    /// A request whose only good answer is `OK`.
    pub async fn command(&self, command: &str) -> io::Result<()> {
        let reply = self.request(command).await?;
        if reply.trim() == "OK" {
            Ok(())
        } else {
            // Without the arguments: they may contain a password.
            let verb = command.split(' ').next().unwrap_or_default();
            Err(io::Error::other(format!("{verb}: {}", reply.trim())))
        }
    }

    /// The next event, without its priority prefix.
    pub async fn event(&self) -> io::Result<String> {
        let message = self.receive().await?;
        Ok(message
            .strip_prefix('<')
            .and_then(|rest| rest.split_once('>'))
            .map_or(message.as_str(), |(_, event)| event)
            .trim()
            .to_owned())
    }

    async fn receive(&self) -> io::Result<String> {
        let mut buffer = vec![0; MAX_MESSAGE_BYTES];
        let length = self.socket.recv(&mut buffer).await?;
        buffer.truncate(length);
        Ok(String::from_utf8_lossy(&buffer).into_owned())
    }
}

/// `key=value` lines, as `STATUS` answers.
pub fn field<'a>(reply: &'a str, key: &str) -> Option<&'a str> {
    reply
        .lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
}

/// Undo the escaping of network names. `None` when the name is not text.
pub fn unescape(value: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        rest = tail;
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        let (&code, tail) = rest.split_first()?;
        rest = tail;
        bytes.push(match code {
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'e' => 0x1b,
            b'x' => {
                let digits = std::str::from_utf8(rest.get(..2)?).ok()?;
                rest = &rest[2..];
                u8::from_str_radix(digits, 16).ok()?
            }
            other => other,
        });
    }
    String::from_utf8(bytes)
        .ok()
        .filter(|name| !name.chars().any(char::is_control))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Security {
    Open,
    Password,
    /// Company logins and the like.
    Unsupported,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScanResult {
    pub ssid: String,
    pub signal: i32,
    pub security: Security,
}

/// `SCAN_RESULTS`: a header, then tab-separated address, frequency, signal,
/// flags and name. One entry per name, the strongest, best first.
pub fn scan_results(reply: &str) -> Vec<ScanResult> {
    let mut found: Vec<ScanResult> = Vec::new();
    for line in reply.lines().skip(1) {
        let mut columns = line.splitn(5, '\t').skip(2);
        let (Some(signal), Some(flags), Some(name)) =
            (columns.next(), columns.next(), columns.next())
        else {
            continue;
        };
        let (Ok(signal), Some(ssid)) = (signal.parse(), unescape(name)) else {
            continue;
        };
        if ssid.is_empty() {
            continue;
        }
        let result = ScanResult {
            ssid,
            signal,
            security: security(flags),
        };
        match found.iter_mut().find(|other| other.ssid == result.ssid) {
            Some(other) if other.signal < result.signal => *other = result,
            Some(_) => {}
            None => found.push(result),
        }
    }
    found.sort_by_key(|result| -result.signal);
    found
}

fn security(flags: &str) -> Security {
    if flags.contains("PSK") || flags.contains("SAE") {
        Security::Password
    } else if flags.contains("EAP") || flags.contains("WEP") || flags.contains("OWE") {
        Security::Unsupported
    } else {
        Security::Open
    }
}

/// `LIST_NETWORKS`: a header, then tab-separated id, name, address, flags.
pub fn networks(reply: &str) -> Vec<(u32, String)> {
    reply
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut columns = line.split('\t');
            Some((columns.next()?.parse().ok()?, unescape(columns.next()?)?))
        })
        .collect()
}

pub fn hex(value: &str) -> String {
    use std::fmt::Write as _;
    value.bytes().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_results_keep_the_strongest_of_each_name() {
        let reply = "bssid / frequency / signal level / flags / ssid\n\
            00:00:00:00:00:01\t2412\t-80\t[WPA2-PSK-CCMP][ESS]\tHome\n\
            00:00:00:00:00:02\t5180\t-40\t[WPA2-PSK+SAE-CCMP][ESS]\tHome\n\
            00:00:00:00:00:03\t2412\t-30\t[ESS]\tCaf\\xc3\\xa9\n\
            00:00:00:00:00:04\t2412\t-50\t[WPA2-EAP-CCMP][ESS]\tOffice\n\
            00:00:00:00:00:05\t2412\t-20\t[ESS]\t\n\
            00:00:00:00:00:06\t2412\t-20\t[ESS]\t\\x00\\x00\n";
        let found = scan_results(reply);
        let names: Vec<_> = found
            .iter()
            .map(|result| (result.ssid.as_str(), result.signal, result.security))
            .collect();
        assert_eq!(
            names,
            [
                ("Café", -30, Security::Open),
                ("Home", -40, Security::Password),
                ("Office", -50, Security::Unsupported),
            ]
        );
    }

    #[test]
    fn names_are_unescaped() {
        assert_eq!(unescape(r#"a\"b\\c"#).as_deref(), Some("a\"b\\c"));
        assert_eq!(unescape(r"\xff\xfe"), None);
        assert_eq!(unescape(r"broken\"), None);
    }

    #[test]
    fn status_fields_match_whole_keys() {
        let reply = "bssid=00:01\nssid=Home\nwpa_state=COMPLETED\n";
        assert_eq!(field(reply, "ssid"), Some("Home"));
        assert_eq!(field(reply, "wpa_state"), Some("COMPLETED"));
        assert_eq!(field(reply, "ip_address"), None);
    }
}
