//! Covers and logos, served by the device itself.
//!
//! They come from wherever a source found them: a station's website, or a
//! media server that speaks plain HTTP, from which a page that came over HTTPS
//! must not load anything. Clients therefore get an address on the device
//! instead, and the device fetches the picture when it is asked for.
//!
//! That address contains the original one, signed: the device fetches only
//! what a source has named, not what a client makes up. Nothing is kept, so a
//! list of hundreds of stations costs no memory.
//!
//! The cover from a phone is no address but a file that Batahola keeps while
//! the track is on.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, Uri, header};
use axum::response::Response;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http_body_util::{Empty, Limited};
use hyper::body::{Bytes, Incoming};
use hyper_util::rt::TokioIo;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite};
use tokio::net::{TcpStream, lookup_host};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

use crate::{logo, problem::Problem};

const PREFIX: &str = "/api/v1/artwork/";
/// Before the name of a [`logo`]. It is looked for first, and none is long
/// enough to be a signed address.
const LOGO: &str = "source-";
const SIGNATURE: usize = 16;
const CERTIFICATES: &str = "/etc/ssl/certs/ca-certificates.crt";
/// Where Batahola and its plugins put files for others.
const FILES: &str = "file:///run/batahola/";
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_REDIRECTS: usize = 4;
/// To the start of the answer.
const ANSWER: Duration = Duration::from_secs(8);
/// To the end of the picture; what is left then is cut off.
const TRANSFER: Duration = Duration::from_secs(30);
/// At once; a list asks for many.
static TRANSFERS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(4)));
const TYPES: [&str; 10] = [
    "image/jpeg",
    "image/jpg",
    "image/png",
    "image/webp",
    "image/gif",
    "image/avif",
    "image/bmp",
    "image/svg+xml",
    "image/x-icon",
    "image/vnd.microsoft.icon",
];

/// Another one after every start; clients then get new addresses anyway.
static KEY: LazyLock<[u8; 32]> = LazyLock::new(|| {
    let mut key = [0; 32];
    rand::fill(&mut key);
    key
});

fn signature(url: &str) -> [u8; SIGNATURE] {
    // Hashed twice, so that nothing can be appended to a signed address.
    let inner = Sha256::new()
        .chain_update(*KEY)
        .chain_update(url)
        .finalize();
    let outer = Sha256::new()
        .chain_update(*KEY)
        .chain_update(inner)
        .finalize();
    let mut signature = [0; SIGNATURE];
    signature.copy_from_slice(&outer[..SIGNATURE]);
    signature
}

fn is_web(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

fn is_file(url: &str) -> bool {
    url.starts_with(FILES) && !url.split('/').any(|part| part == "..")
}

/// The path at which the device serves the picture that is at `url`.
pub fn path(url: &str) -> Option<String> {
    if !is_web(url) && !is_file(url) {
        return None;
    }
    let mut signed = signature(url).to_vec();
    signed.extend_from_slice(url.as_bytes());
    Some(format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(signed)))
}

/// The path of the logo for a source with this icon.
pub fn logo_path(icon: &str) -> Option<String> {
    logo::name(icon).map(|name| format!("{PREFIX}{LOGO}{name}"))
}

/// The address that a [`path`] stands for, to keep it. `None` also for one from
/// before the last start, and for a file, which is gone soon.
pub fn original(path: &str) -> Option<String> {
    open(path.strip_prefix(PREFIX)?).filter(|url| is_web(url))
}

/// The address inside the last segment of a [`path`].
fn open(id: &str) -> Option<String> {
    let signed = URL_SAFE_NO_PAD.decode(id).ok()?;
    let (given, url) = signed.split_at_checked(SIGNATURE)?;
    let url = std::str::from_utf8(url).ok()?;
    bool::from(signature(url)[..].ct_eq(given)).then(|| url.to_owned())
}

/// Whether a source may send us to `address`: not to the device itself.
fn allowed(address: IpAddr) -> bool {
    let address = address.to_canonical();
    let broadcast = matches!(address, IpAddr::V4(address) if address.is_broadcast());
    !(address.is_loopback() || address.is_unspecified() || address.is_multicast() || broadcast)
}

/// The picture that `id` stands for, streamed.
///
/// # Errors
///
/// Not found, unless `id` comes from [`path`] or [`logo_path`]; a bad gateway if there is no
/// picture.
pub async fn serve(id: &str) -> Result<Response, Problem> {
    if let Some(logo) = id.strip_prefix(LOGO).and_then(logo::draw) {
        return Ok(picture("image/svg+xml", Body::from(logo)));
    }
    let url = open(id).ok_or_else(Problem::not_found)?;
    let answer = match url.strip_prefix("file://") {
        Some(file) => read(file).await,
        None => fetch(&url, allowed).await,
    };
    let answer = answer.map_err(|detail| {
        tracing::debug!(%detail, "no picture");
        Problem::new(StatusCode::BAD_GATEWAY, "upstream_failed").detail(detail)
    })?;
    Ok(answer)
}

/// The picture in a file, which is small enough to be read at once.
async fn read(file: &str) -> Result<Response, String> {
    let file = tokio::fs::File::open(file)
        .await
        .map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| error.to_string())?;
    let kind = if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.starts_with(b"\x89PNG") {
        "image/png"
    } else {
        return Err("not a picture".to_owned());
    };
    Ok(picture(kind, Body::from(bytes)))
}

async fn fetch(url: &str, allowed: fn(IpAddr) -> bool) -> Result<Response, String> {
    let permit = Arc::clone(&TRANSFERS)
        .acquire_owned()
        .await
        .map_err(|error| error.to_string())?;
    let answer = timeout(ANSWER, follow(url, allowed, &Arc::new(permit)))
        .await
        .map_err(|_| "no answer in time".to_owned())??;
    let kind = answer
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(';').next().unwrap_or_default().trim())
        .and_then(|value| {
            TYPES
                .into_iter()
                .find(|kind| kind.eq_ignore_ascii_case(value))
        })
        .ok_or("not a picture")?;
    let body = Body::new(Limited::new(answer.into_body(), MAX_BYTES));
    Ok(picture(kind, body))
}

fn picture(kind: &'static str, body: Body) -> Response {
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_TYPE, kind),
        (header::CACHE_CONTROL, "private, max-age=86400"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        // An SVG that is opened by itself is a document, and could run scripts
        // as if they were ours.
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'unsafe-inline'; sandbox",
        ),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

async fn follow(
    url: &str,
    allowed: fn(IpAddr) -> bool,
    permit: &Arc<OwnedSemaphorePermit>,
) -> Result<axum::http::Response<Incoming>, String> {
    let mut uri: Uri = url.parse().map_err(|_| "not an address".to_owned())?;
    for _ in 0..=MAX_REDIRECTS {
        let answer = ask(&uri, allowed, permit).await?;
        if answer.status() == StatusCode::OK {
            return Ok(answer);
        }
        if !answer.status().is_redirection() {
            return Err(format!("the server says {}", answer.status()));
        }
        uri = answer
            .headers()
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|location| redirected(&uri, location))
            .ok_or("redirected to nowhere")?;
    }
    Err("redirected too often".to_owned())
}

/// Where `location` leads from `from`: a whole address, or a path there.
fn redirected(from: &Uri, location: &str) -> Option<Uri> {
    let location = location.split('#').next()?;
    if let Some(rest) = location.strip_prefix("//") {
        return format!("{}://{rest}", from.scheme_str()?).parse().ok();
    }
    if location.starts_with('/') {
        return format!("{}://{}{location}", from.scheme_str()?, from.authority()?)
            .parse()
            .ok();
    }
    location.parse().ok()
}

async fn ask(
    uri: &Uri,
    allowed: fn(IpAddr) -> bool,
    permit: &Arc<OwnedSemaphorePermit>,
) -> Result<axum::http::Response<Incoming>, String> {
    let secure = match uri.scheme_str() {
        Some("http") => false,
        Some("https") => true,
        _ => return Err("not a web address".to_owned()),
    };
    let authority = uri.authority().ok_or("not a web address")?;
    let host = authority.host();
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    let port = uri.port_u16().unwrap_or(if secure { 443 } else { 80 });
    let stream = connect(host, port, allowed).await?;
    let request = Request::get(uri.path_and_query().map_or("/", |path| path.as_str()))
        .header(
            header::HOST,
            // Without a user name, should there be one.
            authority.as_str().rsplit('@').next().unwrap_or_default(),
        )
        .header(header::USER_AGENT, "libretouch")
        .header(header::ACCEPT, "image/*")
        .header(header::CONNECTION, "close")
        .body(Empty::new())
        .map_err(|error| error.to_string())?;
    if secure {
        let name = ServerName::try_from(host.to_owned()).map_err(|error| error.to_string())?;
        let stream = TlsConnector::from(client_config().await?)
            .connect(name, stream)
            .await
            .map_err(|error| error.to_string())?;
        send(stream, request, permit).await
    } else {
        send(stream, request, permit).await
    }
}

async fn connect(host: &str, port: u16, allowed: fn(IpAddr) -> bool) -> Result<TcpStream, String> {
    let mut last = "the address is not allowed".to_owned();
    let addresses: Vec<SocketAddr> = lookup_host((host, port))
        .await
        .map_err(|error| error.to_string())?
        .filter(|address| allowed(address.ip()))
        .collect();
    for address in addresses {
        match TcpStream::connect(address).await {
            Ok(stream) => return Ok(stream),
            Err(error) => last = error.to_string(),
        }
    }
    Err(last)
}

async fn send<S>(
    stream: S,
    request: Request<Empty<Bytes>>,
    permit: &Arc<OwnedSemaphorePermit>,
) -> Result<axum::http::Response<Incoming>, String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = hyper::client::conn::http1::Builder::new()
        .max_buf_size(16 * 1024)
        .handshake(TokioIo::new(stream))
        .await
        .map_err(|error| error.to_string())?;
    let permit = Arc::clone(permit);
    tokio::spawn(async move {
        // Ends with the picture, or when nobody wants it any more.
        let _ = timeout(TRANSFER, connection).await;
        drop(permit);
    });
    sender
        .send_request(request)
        .await
        .map_err(|error| error.to_string())
}

/// Read when the first picture needs it: most of it is the list of
/// certificates.
async fn client_config() -> Result<Arc<ClientConfig>, String> {
    static CONFIG: tokio::sync::OnceCell<Arc<ClientConfig>> = tokio::sync::OnceCell::const_new();
    CONFIG
        .get_or_try_init(|| async {
            let pem = tokio::fs::read(CERTIFICATES)
                .await
                .map_err(|error| format!("{CERTIFICATES}: {error}"))?;
            let mut roots = RootCertStore::empty();
            roots.add_parsable_certificates(CertificateDer::pem_slice_iter(&pem).flatten());
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let config = ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|error| error.to_string())?
                .with_root_certificates(roots)
                .with_no_client_auth();
            Ok(Arc::new(config))
        })
        .await
        .cloned()
}

#[cfg(test)]
mod tests {
    use http_body_util::BodyExt as _;
    use tokio::io::AsyncWriteExt as _;
    use tokio::net::TcpListener;

    use super::*;

    fn id(url: &str) -> String {
        path(url).unwrap().strip_prefix(PREFIX).unwrap().to_owned()
    }

    #[test]
    fn only_addresses_we_signed_are_opened() {
        let url = "http://10.0.1.2:8200/AlbumArt/79-2731.jpg?a=b c";
        assert_eq!(open(&id(url)).as_deref(), Some(url));
        assert_eq!(original(&path(url).unwrap()).as_deref(), Some(url));
        assert_eq!(original(url), None);
        assert_eq!(path(url), path(url));
        assert_ne!(path(url), path("http://10.0.1.2:8200/"));
        assert_eq!(path("data:image/png;base64,AA"), None);
        assert_eq!(path("file:///etc/passwd"), None);
        assert_eq!(path(""), None);

        let mut signed = URL_SAFE_NO_PAD.decode(id(url)).unwrap();
        signed.push(b'x');
        assert_eq!(open(&URL_SAFE_NO_PAD.encode(&signed)), None);
        assert_eq!(open(&URL_SAFE_NO_PAD.encode("http://a/")), None);
        assert_eq!(open("???"), None);
        assert_eq!(open(""), None);
    }

    #[tokio::test]
    async fn a_file_is_served_only_from_batahola_and_not_kept() {
        let cover = "file:///run/batahola/bluetooth/cover-1";
        let served = path(cover).unwrap();
        assert_eq!(open(&id(cover)).as_deref(), Some(cover));
        assert_eq!(original(&served), None);
        assert_eq!(path("file:///run/batahola/../secret"), None);
        assert_eq!(path("file:///run/bataholas"), None);

        let file = std::env::temp_dir().join(format!("artwork-{}", std::process::id()));
        let name = file.to_str().unwrap();
        for (bytes, kind) in [
            (&b"\xff\xd8\xff\xe0"[..], Some("image/jpeg")),
            (b"\x89PNG\r\n", Some("image/png")),
            (b"<svg>", None),
        ] {
            std::fs::write(&file, bytes).unwrap();
            let answer = read(name).await.ok();
            let given = answer.as_ref().map(|answer| {
                let kind = &answer.headers()[header::CONTENT_TYPE];
                kind.to_str().unwrap()
            });
            assert_eq!(given, kind);
        }
        std::fs::remove_file(&file).unwrap();
        assert!(read(name).await.is_err());
    }

    #[test]
    fn nobody_sends_us_to_ourselves() {
        for address in ["10.0.1.2", "93.184.216.34", "fd00::1", "2001:db8::1"] {
            assert!(allowed(address.parse().unwrap()), "{address}");
        }
        for address in [
            "127.0.0.1",
            "::1",
            "::ffff:127.0.0.1",
            "0.0.0.0",
            "::",
            "224.0.0.1",
            "255.255.255.255",
        ] {
            assert!(!allowed(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn a_redirect_can_be_a_path() {
        let from: Uri = "https://a.example:8443/x/y".parse().unwrap();
        let to = |location| redirected(&from, location).map(|uri| uri.to_string());
        assert_eq!(to("/z?q").as_deref(), Some("https://a.example:8443/z?q"));
        assert_eq!(to("//b/z").as_deref(), Some("https://b/z"));
        assert_eq!(to("http://b/z#top").as_deref(), Some("http://b/z"));
    }

    /// A server that gives `answers` one after the other; its address, and
    /// what it was asked.
    async fn server(answers: Vec<String>) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let asked = tokio::spawn(async move {
            let mut asked = Vec::new();
            for answer in answers {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0; 1024];
                let length = stream.read(&mut buffer).await.unwrap();
                stream.write_all(answer.as_bytes()).await.unwrap();
                asked.push(String::from_utf8_lossy(&buffer[..length]).into_owned());
            }
            asked
        });
        (format!("http://{address}"), asked)
    }

    fn answer(head: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {head}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn a_picture_is_passed_on_and_redirects_are_followed() {
        let (base, asked) = server(vec![
            answer("302 Found\r\nLocation: /real.jpg", ""),
            answer(
                "200 OK\r\nContent-Type: Image/JPEG\r\nSet-Cookie: a=b",
                "abc",
            ),
        ])
        .await;
        let response = fetch(&format!("{base}/art/1.jpg?size=2"), |_| true)
            .await
            .unwrap();
        assert_eq!(response.headers()[header::CONTENT_TYPE], "image/jpeg");
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], b"abc");
        let asked = asked.await.unwrap();
        assert!(asked[0].starts_with("GET /art/1.jpg?size=2 HTTP/1.1\r\n"));
        assert!(asked[1].starts_with("GET /real.jpg HTTP/1.1\r\n"));
        assert!(asked[1].contains(base.strip_prefix("http://").unwrap()));
    }

    #[tokio::test]
    async fn nothing_but_a_picture_is_passed_on() {
        for answer in [
            answer("200 OK\r\nContent-Type: text/html", "abc"),
            answer("200 OK", "abc"),
            answer("302 Found", ""),
            answer("302 Found\r\nLocation: file:///etc/passwd", ""),
            answer("404 Not Found\r\nContent-Type: image/png", "abc"),
            "nonsense".to_owned(),
        ] {
            let (base, _) = server(vec![answer.clone()]).await;
            assert!(fetch(&base, |_| true).await.is_err(), "{answer}");
        }
        // The real rule: not from the device itself.
        let (base, _) = server(vec![answer("200 OK\r\nContent-Type: image/png", "a")]).await;
        assert!(fetch(&base, allowed).await.is_err());
    }
}
