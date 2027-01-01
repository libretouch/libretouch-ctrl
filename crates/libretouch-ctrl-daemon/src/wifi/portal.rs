//! The sign-in page of the setup network.
//!
//! A phone that joins a network asks a server of its maker whether there is
//! internet. Here every name leads to the device, and every request to one
//! page, which the phone then opens by itself. The page lists the networks in
//! range and joins one of them; nothing else can be done here.
//!
//! Plain HTTP, because a certificate the phone does not know would keep it
//! from opening the page. The setup network is encrypted, with a password that
//! only the display shows, and the sockets are bound to its interface.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, UdpSocket};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;

use super::{SETUP_INTERFACE, WifiHandle};

/// The device's address on the setup network. Not a private one: Android may
/// take a name that leads to a private address for a network without internet,
/// and then opens no page. This one is reserved for documentation (RFC 5737),
/// so that it hides no server.
pub const ADDRESS: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);

const PAGE: &str = include_str!("portal.html");
const CONNECTIONS: usize = 16;
const MAX_HEAD: usize = 8 * 1024;
const MAX_BODY: usize = 1024;
/// For a whole request to arrive, and for its answer to leave.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long systemd-networkd may take to give the interface its address.
const ADDRESS_TRIES: u32 = 100;
const ADDRESS_PAUSE: Duration = Duration::from_millis(100);

/// The running servers; dropping this ends them.
#[derive(Debug)]
pub struct Portal {
    _servers: JoinSet<()>,
}

impl Portal {
    pub fn open(wifi: WifiHandle) -> Self {
        let mut servers = JoinSet::new();
        servers.spawn(async move {
            match bind().await {
                Ok((names, pages)) => {
                    tokio::join!(answer_names(names), serve_pages(pages, wifi));
                }
                // The browser app on port 443 still works.
                Err(error) => tracing::warn!(%error, "the sign-in page is not available"),
            }
        });
        Self { _servers: servers }
    }
}

async fn bind() -> io::Result<(UdpSocket, TcpListener)> {
    let mut tries = 0;
    loop {
        match try_bind().await {
            Err(error)
                if error.kind() == io::ErrorKind::AddrNotAvailable && tries < ADDRESS_TRIES =>
            {
                tries += 1;
                tokio::time::sleep(ADDRESS_PAUSE).await;
            }
            result => return result,
        }
    }
}

async fn try_bind() -> io::Result<(UdpSocket, TcpListener)> {
    let interface = Some(SETUP_INTERFACE.as_bytes());
    let names = UdpSocket::bind((ADDRESS, 53)).await?;
    names.bind_device(interface)?;
    let pages = TcpSocket::new_v4()?;
    pages.set_reuseaddr(true)?;
    pages.bind_device(interface)?;
    pages.bind(SocketAddr::from((ADDRESS, 80)))?;
    Ok((names, pages.listen(32)?))
}

// --- names ----------------------------------------------------------------

async fn answer_names(socket: UdpSocket) {
    let mut buffer = [0; 512];
    loop {
        // An error here is about an earlier answer that did not arrive.
        let Ok((length, from)) = socket.recv_from(&mut buffer).await else {
            tokio::task::yield_now().await;
            continue;
        };
        if let Some(answer) = name_answer(&buffer[..length]) {
            let _ = socket.send_to(&answer, from).await;
        }
    }
}

/// The answer to a DNS query: our address for every name, and no other
/// records. Nothing for what is not a plain query.
fn name_answer(query: &[u8]) -> Option<Vec<u8>> {
    const HEADER: usize = 12;
    let header = query.get(..HEADER)?;
    let response_or_opcode = header[2] & 0xf8;
    if response_or_opcode != 0 || header[4..6] != [0, 1] {
        return None;
    }
    let mut end = HEADER;
    loop {
        let label = usize::from(*query.get(end)?);
        end += 1;
        match label {
            0 => break,
            // A question has no compressed names.
            1..=63 => end += label,
            _ => return None,
        }
    }
    let kind = query.get(end..end + 4)?;
    tracing::debug!(name = %String::from_utf8_lossy(&query[HEADER..end]).escape_default(), ?kind, "asked for a name");
    let is_address = kind == [0, 1, 0, 1];
    let mut answer = Vec::with_capacity(end + 20);
    answer.extend_from_slice(&header[..2]);
    // An authoritative response; "recursion desired" is copied.
    answer.extend_from_slice(&[0x84 | (header[2] & 1), 0]);
    answer.extend_from_slice(&[0, 1, 0, u8::from(is_address), 0, 0, 0, 0]);
    answer.extend_from_slice(&query[HEADER..end + 4]);
    if is_address {
        // The name of the question, A, IN, not to be kept, four bytes.
        answer.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 0, 0, 4]);
        answer.extend_from_slice(&ADDRESS.octets());
    }
    Some(answer)
}

// --- pages ----------------------------------------------------------------

async fn serve_pages(listener: TcpListener, wifi: WifiHandle) {
    let free = Arc::new(Semaphore::new(CONNECTIONS));
    let mut connections = JoinSet::new();
    loop {
        let permit = Arc::clone(&free).acquire_owned().await;
        while connections.try_join_next().is_some() {}
        let Ok((stream, _)) = listener.accept().await else {
            tokio::time::sleep(ADDRESS_PAUSE).await;
            continue;
        };
        let wifi = wifi.clone();
        connections.spawn(async move {
            let _permit = permit;
            serve(stream, &wifi).await;
        });
    }
}

async fn serve<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S, wifi: &WifiHandle) {
    let Ok(Some(request)) = timeout(PATIENCE, read_request(&mut stream)).await else {
        return;
    };
    let response = respond(&request, wifi).await;
    let _ = timeout(PATIENCE, async {
        stream.write_all(&response).await?;
        stream.shutdown().await
    })
    .await;
}

#[derive(Debug, Default, Eq, PartialEq)]
struct Request {
    method: String,
    path: String,
    host: String,
    /// Whether the page's own script sent it: a page from elsewhere cannot
    /// set this header without asking first.
    from_page: bool,
    body: Vec<u8>,
}

/// Read one request. `None` if it is none, or too long.
async fn read_request(stream: &mut (impl AsyncRead + Unpin)) -> Option<Request> {
    let mut data = Vec::new();
    let head = loop {
        if let Some(at) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            break at;
        }
        if data.len() > MAX_HEAD || stream.read_buf(&mut data).await.ok()? == 0 {
            return None;
        }
    };
    let mut body = data.split_off(head + 4);
    let text = String::from_utf8(data).ok()?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let mut request = Request {
        method: first.next()?.into(),
        path: first.next()?.into(),
        ..Request::default()
    };
    let mut length = 0;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "host" => request.host = value.into(),
            "content-length" => length = value.parse().ok()?,
            "x-requested-with" => request.from_page = value == "libretouch",
            _ => {}
        }
    }
    if length > MAX_BODY {
        return None;
    }
    while body.len() < length {
        if stream.read_buf(&mut body).await.ok()? == 0 {
            return None;
        }
    }
    body.truncate(length);
    request.body = body;
    Some(request)
}

#[derive(Serialize)]
struct Network {
    ssid: String,
    signal: i32,
    password: bool,
}

#[derive(Deserialize)]
struct Choice {
    ssid: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    hidden: bool,
}

async fn respond(request: &Request, wifi: &WifiHandle) -> Vec<u8> {
    let own = ADDRESS.to_string();
    tracing::debug!(
        request.method,
        request.host,
        request.path,
        "asked for a page"
    );
    if request.host != own && request.host != format!("{own}:80") {
        // The phone's question whether there is internet, or any other page.
        return response(
            "302 Found",
            "text/plain",
            "",
            &format!("Location: http://{own}/\r\n"),
        );
    }
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/networks") if request.from_page => match wifi.scan().await {
            Ok(networks) => {
                let mut networks: Vec<_> = networks
                    .into_iter()
                    // A signal of 0 is a saved network out of range.
                    .filter(|network| {
                        network.signal != 0
                            && network.security != libretouch_control_ipc::wifi::UNSUPPORTED
                    })
                    .map(|network| Network {
                        password: network.security != libretouch_control_ipc::wifi::OPEN,
                        signal: network.signal,
                        ssid: network.ssid,
                    })
                    .collect();
                networks.sort_by_key(|network| std::cmp::Reverse(network.signal));
                let body = serde_json::to_string(&networks).unwrap_or_default();
                response("200 OK", "application/json", &body, "")
            }
            Err(error) => failure(&error.to_string()),
        },
        ("POST", "/join") if request.from_page => {
            let Ok(choice) = serde_json::from_slice::<Choice>(&request.body) else {
                return failure("this request is not valid");
            };
            match wifi.join(choice.ssid, choice.password, choice.hidden).await {
                Ok(()) => response("200 OK", "text/plain", "", ""),
                Err(error) => failure(&error.to_string()),
            }
        }
        ("GET" | "HEAD", "/") => response("200 OK", "text/html; charset=utf-8", PAGE, ""),
        _ => response("404 Not Found", "text/plain", "", ""),
    }
}

fn failure(text: &str) -> Vec<u8> {
    response("409 Conflict", "text/plain; charset=utf-8", text, "")
}

fn response(status: &str, kind: &str, body: &str, headers: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n{headers}\r\n{body}",
        body.len()
    )
    .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(kind: [u8; 4]) -> Vec<u8> {
        let mut query = vec![0xab, 0xcd, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        query.extend_from_slice(b"\x05check\x07example\x00");
        query.extend_from_slice(&kind);
        query
    }

    #[test]
    fn every_name_is_ours() {
        let answer = name_answer(&query([0, 1, 0, 1])).unwrap();
        assert_eq!(answer[..8], [0xab, 0xcd, 0x85, 0, 0, 1, 0, 1]);
        assert!(answer.ends_with(&[0, 4, 192, 0, 2, 1]));
        // No IPv6 address, but the name exists.
        let answer = name_answer(&query([0, 28, 0, 1])).unwrap();
        assert_eq!(answer[..8], [0xab, 0xcd, 0x85, 0, 0, 1, 0, 0]);
        assert_eq!(answer.len(), query([0, 28, 0, 1]).len());
    }

    #[test]
    fn what_is_no_query_gets_no_answer() {
        let whole = query([0, 1, 0, 1]);
        for length in 0..whole.len() {
            assert_eq!(name_answer(&whole[..length]), None, "{length}");
        }
        let mut response = whole.clone();
        response[2] |= 0x80;
        assert_eq!(name_answer(&response), None);
        let mut compressed = whole;
        compressed[12] = 0xc0;
        assert_eq!(name_answer(&compressed), None);
    }

    async fn ask(request: &str) -> String {
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        client.write_all(request.as_bytes()).await.unwrap();
        serve(server, &WifiHandle::disabled()).await;
        let mut answer = String::new();
        client.read_to_string(&mut answer).await.unwrap();
        answer
    }

    #[tokio::test]
    async fn the_phones_check_leads_to_the_page() {
        let check = ask("GET /generate_204 HTTP/1.1\r\nHost: check.example\r\n\r\n").await;
        assert!(check.starts_with("HTTP/1.1 302 "), "{check}");
        assert!(check.contains("\r\nLocation: http://192.0.2.1/\r\n"));
        let page = ask("GET / HTTP/1.1\r\nhost: 192.0.2.1\r\n\r\n").await;
        assert!(page.starts_with("HTTP/1.1 200 ") && page.ends_with("</html>\n"));
    }

    #[tokio::test]
    async fn only_the_page_itself_can_join() {
        let join = |header: &str| {
            format!(
                "POST /join HTTP/1.1\r\nHost: 192.0.2.1\r\n{header}\
                 Content-Length: 15\r\n\r\n{{\"ssid\":\"Home\"}}"
            )
        };
        assert!(ask(&join("")).await.starts_with("HTTP/1.1 404 "));
        let answer = ask(&join("X-Requested-With: libretouch\r\n")).await;
        // It got as far as the Wi-Fi, which this test has none of.
        assert!(answer.starts_with("HTTP/1.1 409 "), "{answer}");
        assert!(answer.ends_with("Wi-Fi is not available"));
    }

    #[tokio::test]
    async fn requests_that_are_too_long_are_dropped() {
        let long = format!("GET /{} HTTP/1.1\r\n", "a".repeat(MAX_HEAD));
        assert_eq!(ask(&long).await, "");
        let body = "POST /join HTTP/1.1\r\nContent-Length: 1000000\r\n\r\n";
        assert_eq!(ask(body).await, "");
    }
}
