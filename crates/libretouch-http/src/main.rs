//! libretouch-http: the device's REST API and browser app, over HTTPS.
//!
//! A separate process from libretouch-ctrl: it terminates TLS, authorizes
//! clients and translates between HTTP and the daemons' D-Bus interfaces
//! (`docs/http-api.md`). systemd hands it the listening socket
//! (`libretouch-http.socket`); started by hand it binds `--listen`.

mod api;
mod artwork;
mod batahola;
mod bus;
mod clients;
mod enroll;
mod events;
mod logo;
mod ports;
mod problem;
mod tls;
mod web;

#[cfg(test)]
mod tests;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use axum::Extension;
use clap::Parser;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use serde::Deserialize;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_rustls::TlsAcceptor;

use crate::api::Peer;
use crate::clients::{ClientKind, ClientStore};

#[derive(Debug, Parser)]
#[command(name = "libretouch-http", version, about)]
struct Args {
    /// Configuration file; missing is fine, malformed is not.
    #[arg(long, default_value = "/etc/libretouch-http/config.toml")]
    config: PathBuf,
    /// State directory: TLS identity and enrolled clients. Defaults to
    /// systemd's $STATE_DIRECTORY.
    #[arg(
        long,
        env = "STATE_DIRECTORY",
        default_value = "/var/lib/libretouch-http"
    )]
    state_dir: PathBuf,
    /// Where libretouch-ctrl kept the TLS identity and clients of its own
    /// HTTPS API; taken over once.
    #[arg(long, default_value = "/var/lib/libretouch-ctrl")]
    previous_state_dir: PathBuf,
    /// Address to bind when systemd passes no socket.
    #[arg(long, default_value = "[::]:8443")]
    listen: SocketAddr,
    /// Bus of libretouch-ctrl and Batahola (an address); default: the
    /// system bus.
    #[arg(long, env = "LIBRETOUCH_HTTP_BUS")]
    bus: Option<String>,
    /// Enroll a client offline and print its bearer token, then exit.
    /// Stop the service first.
    #[arg(long, value_name = "NAME")]
    provision_client: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    http: HttpConfig,
    web: WebConfig,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct HttpConfig {
    /// Extra names for the certificate.
    subject_alt_names: Vec<String>,
    max_connections: usize,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct WebConfig {
    root: PathBuf,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            subject_alt_names: Vec::new(),
            max_connections: 32,
        }
    }
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            root: PathBuf::from("/usr/share/libretouch-http/web"),
        }
    }
}

fn load_config(path: &std::path::Path) -> anyhow::Result<Config> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("parsing {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// The listening socket systemd passed, or one bound to `fallback`.
async fn listener(fallback: SocketAddr) -> anyhow::Result<TcpListener> {
    let mut fds = listenfd::ListenFd::from_env();
    if let Some(listener) = fds
        .take_tcp_listener(0)
        .context("taking the systemd socket")?
    {
        listener.set_nonblocking(true)?;
        tracing::info!(address = ?listener.local_addr().ok(), "using the socket from systemd");
        return Ok(TcpListener::from_std(listener)?);
    }
    tracing::info!(%fallback, "no socket from systemd; binding one");
    Ok(TcpListener::bind(fallback).await?)
}

/// Tell systemd that requests are answered from now on (`Type=notify`), which
/// is what units ordered after this one wait for. Without systemd, nothing.
fn notify_ready() -> std::io::Result<()> {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixDatagram};

    let Some(socket) = std::env::var_os("NOTIFY_SOCKET") else {
        return Ok(());
    };
    let address = match socket.as_encoded_bytes().strip_prefix(b"@") {
        Some(name) => SocketAddr::from_abstract_name(name)?,
        None => SocketAddr::from_pathname(&socket)?,
    };
    UnixDatagram::unbound()?.send_to_addr(b"READY=1", &address)?;
    Ok(())
}

/// Names for the certificate: the configured ones and the generic one.
fn subject_alt_names(config: &HttpConfig) -> Vec<String> {
    let mut names = vec!["libretouch.local".to_owned()];
    names.extend(config.subject_alt_names.iter().cloned());
    names
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let config = load_config(&args.config)?;
    std::fs::create_dir_all(&args.state_dir)
        .with_context(|| format!("creating {}", args.state_dir.display()))?;
    let clients = ClientStore::open(
        &args.state_dir,
        Some(&args.previous_state_dir.join("state.json")),
    )
    .context("opening the client store")?;

    if let Some(name) = args.provision_client {
        let issued = clients
            .issue(name.trim(), ClientKind::App)
            .context("enrolling the client")?;
        println!("client_id={}", issued.client_id);
        println!("token={}", issued.token);
        return Ok(());
    }

    let identity = tls::load_or_generate(
        &args.state_dir,
        &subject_alt_names(&config.http),
        Some(&args.previous_state_dir),
    )
    .context("loading the TLS identity")?;
    tracing::info!(fingerprint = %identity.fingerprint, "TLS identity");

    let connection = match &args.bus {
        Some(address) => {
            zbus::connection::Builder::address(address.as_str())
                .build()
                .await
        }
        None => zbus::Connection::system().await,
    }
    .context("connecting to the bus")?;
    let device = bus::CtrlBus::new(&connection)
        .await
        .context("reaching libretouch-ctrl")?;
    let player = bus::BataholaBus::new(&connection)
        .await
        .context("reaching Batahola")?;
    let web_root = config.web.root.is_dir().then(|| config.web.root.clone());
    if web_root.is_none() {
        tracing::warn!(root = %config.web.root.display(), "no browser app installed");
    }
    let state = api::AppState::new(
        device,
        player,
        clients,
        identity.fingerprint.clone(),
        web_root,
    );
    let app = api::router(state);

    let listener = listener(args.listen).await?;
    let acceptor = TlsAcceptor::from(identity.server_config);
    let connections = Arc::new(Semaphore::new(config.http.max_connections.max(1)));
    tracing::info!("serving");
    notify_ready().context("telling systemd that the service is ready")?;
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                tracing::debug!(%error, "accept failed");
                continue;
            }
        };
        let Ok(permit) = Arc::clone(&connections).try_acquire_owned() else {
            continue;
        };
        let acceptor = acceptor.clone();
        let service = app.clone().layer(Extension(Peer(peer.ip().to_canonical())));
        tokio::spawn(async move {
            let _permit = permit;
            let Ok(Ok(stream)) =
                tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream)).await
            else {
                return;
            };
            let mut builder = hyper::server::conn::http1::Builder::new();
            builder.max_headers(48).max_buf_size(16 * 1024);
            let service = TowerToHyperService::new(service);
            if let Err(error) = builder
                .serve_connection(TokioIo::new(stream), service)
                .await
            {
                tracing::debug!(%peer, %error, "connection ended");
            }
        });
    }
}
