//! The D-Bus surface and the event loop.
//!
//! The interface is deliberately tiny: pixels in, panel off, that is all. It
//! describes the *panel*, not the UI, so it does not change when a client
//! grows a new screen. Everything about layout, fonts and what a "pairing
//! view" looks like stays in the client, along with its tests.

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::StreamExt as _;
use tokio::net::UnixDatagram;
use tokio::sync::Mutex;
use tokio::task::AbortHandle;
use tokio::time::Instant;
use zbus::{connection, fdo, interface, names::UniqueName};

use crate::drm::{DisplayError, Output};
use crate::frame::{
    DISPLAY_HEIGHT, DISPLAY_WIDTH, GREY4_FRAME_BYTES, Grey4Frame, WIRE_BITS_PER_PIXEL,
};
use crate::link;
use crate::phase::{Action, Machine, Phase};
use crate::splash::{self, Ending, Progress, Splash};

pub const BUS_NAME: &str = "org.libretouch.Display";
pub const OBJECT_PATH: &str = "/org/libretouch/Display";

/// Everything the interface and the splash timer both touch.
#[derive(Debug)]
struct Inner {
    output: Output,
    machine: Machine,
    /// Unique bus name of the client that owns the panel, so its departure
    /// can be noticed. Not the well-known name: a client is identified by its
    /// connection, and that is what vanishes when it dies.
    client: Option<String>,
    /// The task that serves the client's direct connection, if it has one.
    link: Option<AbortHandle>,
    /// Whether the last operation on the panel failed.
    ///
    /// A panel that cannot be driven fails on *every* frame, and clients push
    /// frames continuously, so the failure that matters is the first one. The
    /// boot instance on hardware produced 665 identical `present failed`
    /// lines, which is not 665 pieces of information -- it is one, repeated
    /// until everything that explained it had scrolled out of reach.
    failing: bool,
}

impl Inner {
    /// Make a client the owner of the panel.
    ///
    /// Last writer wins, matching how Batahola arbitrates audio sources. There
    /// is one client today; if that ever stops being true this is the place to
    /// revisit, and the log says when.
    fn claim(&mut self, sender: &str) {
        if self.client.as_deref() == Some(sender) {
            return;
        }
        if let Some(previous) = &self.client {
            tracing::info!(%previous, new = %sender, "panel taken over by another client");
        } else {
            tracing::info!(client = %sender, "client claimed the panel");
        }
        self.client = Some(sender.to_owned());
    }

    /// The owner has gone or given up the panel.
    fn client_gone(&mut self) {
        self.client = None;
        if let Some(link) = self.link.take() {
            link.abort();
        }
        let action = self.machine.client_gone();
        self.apply(action);
    }

    /// Carry out what the phase machine decided.
    fn apply(&mut self, action: Action) {
        match action {
            Action::None => {}
            Action::Show(frame) => {
                let result = self.output.show(&frame);
                self.note("present", result);
            }
            Action::Disable => {
                let result = self.output.disable();
                self.note("disable the panel", result);
            }
        }
    }

    /// Report a panel operation, saying a persistent failure once.
    fn note(&mut self, operation: &str, result: Result<(), DisplayError>) {
        match result {
            Ok(()) => {
                if self.failing {
                    self.failing = false;
                    tracing::info!(operation, "the panel is responding again");
                }
            }
            Err(error) if self.failing => {
                tracing::debug!(%error, operation, "panel operation still failing");
            }
            Err(error) => {
                self.failing = true;
                tracing::error!(
                    %error,
                    operation,
                    "panel operation failed; repeats are logged at debug until it recovers"
                );
            }
        }
    }
}

#[derive(Debug, Clone)]
struct Display {
    inner: Arc<Mutex<Inner>>,
}

// The property accessors take no await, but the interface macro requires the
// async signature, so the lint cannot be satisfied without breaking zbus.
#[allow(clippy::unused_async)]
#[interface(name = "org.libretouch.Display1")]
impl Display {
    /// Put a frame on the panel.
    ///
    /// `frame` is exactly `GREY4_FRAME_BYTES` of 4bpp greyscale, two pixels
    /// per byte, even x in the high nibble -- the `DRM_FORMAT_R4` layout.
    ///
    /// Presenting while the progress bar is shown does not cut it off: the
    /// frame is held and shown once the bar has faded out. The call returns
    /// immediately either way; it is not a promise that the frame is lit yet.
    async fn present(
        &self,
        // Read from the message in one piece; a `Vec<u8>` would be read byte
        // by byte, which is a good part of the cost of a frame.
        frame: serde_bytes::ByteBuf,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> fdo::Result<()> {
        let frame = Grey4Frame::from_wire(frame.into_vec())
            .map_err(|error| fdo::Error::InvalidArgs(error.to_string()))?;
        let sender = sender_of(&header)?;

        let mut inner = self.inner.lock().await;
        inner.claim(&sender);
        let action = inner.machine.present(frame);
        inner.apply(action);
        Ok(())
    }

    /// Open a direct connection for frames that are due at a given time.
    ///
    /// Returns the client's end of a pair of datagram sockets; `link.rs`
    /// describes the messages. A second call replaces the first connection.
    async fn connect(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> fdo::Result<zbus::OwnedFd> {
        let sender = sender_of(&header)?;
        let failed = |error: std::io::Error| fdo::Error::Failed(error.to_string());
        let (ours, theirs) = UnixDatagram::pair().map_err(failed)?;
        let theirs = OwnedFd::from(theirs.into_std().map_err(failed)?);

        let mut inner = self.inner.lock().await;
        let shared = Arc::clone(&self.inner);
        let task = tokio::spawn(async move {
            let error = link::run(ours, |picture| {
                let (shared, sender) = (Arc::clone(&shared), sender.clone());
                async move {
                    let mut inner = shared.lock().await;
                    inner.claim(&sender);
                    let action = match picture {
                        Some(frame) => inner.machine.present(frame),
                        None => inner.machine.blank(),
                    };
                    inner.apply(action);
                }
            })
            .await;
            tracing::warn!(client = %sender, %error, "dropping a client's connection");
        });
        if let Some(previous) = inner.link.replace(task.abort_handle()) {
            previous.abort();
        }
        Ok(theirs.into())
    }

    /// Turn the panel off while keeping the claim.
    ///
    /// For standby: the client stays responsible for the panel and can bring
    /// it back with the next `Present`.
    async fn blank(&self, #[zbus(header)] header: zbus::message::Header<'_>) -> fdo::Result<()> {
        let sender = sender_of(&header)?;
        let mut inner = self.inner.lock().await;
        inner.claim(&sender);
        let action = inner.machine.blank();
        inner.apply(action);
        Ok(())
    }

    /// Give up the panel. The server disables it.
    async fn release(&self, #[zbus(header)] header: zbus::message::Header<'_>) -> fdo::Result<()> {
        let sender = sender_of(&header)?;
        let mut inner = self.inner.lock().await;
        if inner.client.as_deref() != Some(sender.as_str()) {
            // Releasing something you do not hold is a no-op rather than an
            // error: it makes client shutdown paths simpler and cannot hurt.
            return Ok(());
        }
        inner.client_gone();
        Ok(())
    }

    /// Panel width in pixels.
    #[zbus(property)]
    async fn width(&self) -> u32 {
        DISPLAY_WIDTH
    }

    /// Panel height in pixels.
    #[zbus(property)]
    async fn height(&self) -> u32 {
        DISPLAY_HEIGHT
    }

    /// Bits per pixel on the wire. Clients size their buffers from this
    /// rather than assuming, so a panel change does not silently corrupt.
    #[zbus(property)]
    async fn bits_per_pixel(&self) -> u32 {
        WIRE_BITS_PER_PIXEL
    }

    /// Exact size of a `Present` payload.
    #[zbus(property)]
    async fn frame_bytes(&self) -> u32 {
        u32::try_from(GREY4_FRAME_BYTES).unwrap_or(u32::MAX)
    }

    /// Brightness in percent of the usual one, 1 to 100. It stays until it is
    /// set again, also while the panel is off.
    #[zbus(property)]
    async fn brightness(&self) -> u32 {
        self.inner.lock().await.output.brightness().into()
    }

    #[zbus(property)]
    async fn set_brightness(&self, percent: u32) -> fdo::Result<()> {
        let percent = u8::try_from(percent)
            .ok()
            .filter(|percent| (1..=100).contains(percent))
            .ok_or_else(|| fdo::Error::InvalidArgs("brightness must be 1 to 100".into()))?;
        self.inner
            .lock()
            .await
            .output
            .set_brightness(percent)
            .map_err(|error| fdo::Error::Failed(error.to_string()))
    }

    /// "splash", "handing-over", "client" or "off". Diagnostics only --
    /// clients must not branch on it, because it races with their own calls.
    #[zbus(property)]
    async fn phase(&self) -> String {
        self.inner.lock().await.machine.phase().as_str().to_owned()
    }
}

fn sender_of(header: &zbus::message::Header<'_>) -> fdo::Result<String> {
    header
        .sender()
        .map(UniqueName::to_string)
        .ok_or_else(|| fdo::Error::Failed("message has no sender".into()))
}

pub async fn run(output: Output, splash_timeout: Duration) -> Result<()> {
    let inner = Arc::new(Mutex::new(Inner {
        output,
        machine: Machine::new(splash_timeout),
        client: None,
        link: None,
        failing: false,
    }));

    // Order matters here, and it is the opposite of the obvious one.
    //
    // The panel is driven first, before any thought is given to D-Bus. This
    // unit starts as early as the DRM device exists -- well before
    // dbus.service -- because the whole point of a boot splash is to be up
    // while the rest of the system still is not. Connecting to the bus first
    // would mean no splash at all on a boot where dbus is slow, and no splash
    // ever on a boot where it fails.
    //
    // So: the progress bar now, bus when it turns up. Nothing about showing frames
    // needs a bus; only accepting frames from a client does.
    tokio::spawn(drive_splash(inner.clone()));

    // Retries forever rather than failing. There is no useful "give up" here:
    // if the bus never appears the splash timeout still disables the panel,
    // and if it appears late the server simply starts accepting clients late.
    let _connection = serve_when_bus_arrives(inner.clone()).await;

    shutdown_signal().await;
    tracing::info!("shutting down");
    Ok(())
}

async fn shutdown_signal() {
    let mut terminate =
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(signal) => signal,
            Err(error) => {
                tracing::warn!(%error, "cannot listen for SIGTERM; SIGINT only");
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
}

/// Connect to the system bus, however long that takes, then serve.
async fn serve_when_bus_arrives(inner: Arc<Mutex<Inner>>) -> zbus::Connection {
    const INITIAL: Duration = Duration::from_millis(100);
    const MAX: Duration = Duration::from_secs(5);

    let mut backoff = INITIAL;
    let mut complained = false;
    loop {
        match try_serve(inner.clone()).await {
            Ok(connection) => {
                tracing::info!(bus = BUS_NAME, "display server ready");
                tokio::spawn(watch_clients(connection.clone(), inner.clone()));
                return connection;
            }
            Err(error) => {
                // Logged once at warn, then quietly: on an early boot the
                // first few failures are entirely expected and should not
                // look like a fault.
                if complained {
                    tracing::debug!(%error, "system bus still unavailable");
                } else {
                    tracing::warn!(%error, "system bus not available yet; retrying");
                    complained = true;
                }
                tokio::time::sleep(backoff).await;
                backoff = backoff.saturating_mul(2).min(MAX);
            }
        }
    }
}

async fn try_serve(inner: Arc<Mutex<Inner>>) -> Result<zbus::Connection> {
    let display = Display { inner };
    // The builder reports every failure from build(): connecting to the
    // system bus, requesting the bus name, or exporting the interface.
    connection::Builder::system()
        .name(BUS_NAME)
        .serve_at(OBJECT_PATH, display)
        .build()
        .await
        .context("serve the display interface on the system bus")
}

/// Show the progress bar until a client has the panel or the time is up.
///
/// Runs independently of the bus so the panel is driven as early as possible.
async fn drive_splash(inner: Arc<Mutex<Inner>>) {
    /// Time between two frames.
    const STEP: Duration = Duration::from_millis(50);

    let os_release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let splash = Splash::new(splash::version(&os_release));
    let start = Instant::now();
    let mut steps = Progress::default();
    let mut progress = 0.0;
    // When the end began, and when someone began to wait for it.
    let mut end = None;
    let mut hurry = None;
    // The animation stops when a frame is late, so tell how late one was.
    let mut last = start;
    let mut longest = (Duration::ZERO, Duration::ZERO);
    let (mut looking, mut showing) = (Duration::ZERO, Duration::ZERO);
    loop {
        let began = Instant::now();
        let mut guard = inner.lock().await;
        let ending = match guard.machine.phase() {
            Phase::Splash => {
                let before = Instant::now();
                progress = steps.update(start.elapsed());
                looking = looking.max(before.elapsed());
                Some(Ending::NOT_YET)
            }
            Phase::HandingOver => {
                let now = Instant::now();
                let since = *end.get_or_insert(now);
                if hurry.is_none() && guard.machine.frame_waits() {
                    hurry = Some(now);
                }
                // In a hurry it stays as it was, but for the fading.
                Ending::after(hurry.unwrap_or(now) - since).and_then(|ending| match hurry {
                    Some(hurry) => ending.hurried(now - hurry),
                    None => Some(ending),
                })
            }
            Phase::Client | Phase::Off => return,
        };
        let Some(ending) = ending else {
            let action = guard.machine.splash_completed();
            guard.apply(action);
            tracing::info!(
                longest_ms = longest.0.as_millis(),
                at_ms = longest.1.as_millis(),
                looking_ms = looking.as_millis(),
                showing_ms = showing.as_millis(),
                "longest time between two frames"
            );
            return;
        };
        let frame = splash.frame(progress, start.elapsed(), ending);
        let before = Instant::now();
        guard.apply(Action::Show(Box::new(frame)));
        showing = showing.max(before.elapsed());
        drop(guard);
        longest = longest.max((last.elapsed(), start.elapsed()));
        last = Instant::now();

        // Counted from the start of the frame, so that they come evenly.
        tokio::time::sleep(STEP.saturating_sub(began.elapsed())).await;
        let mut guard = inner.lock().await;
        let action = guard.machine.tick(STEP);
        guard.apply(action);
    }
}

/// Disable the panel when the owning client disappears from the bus.
///
/// Without this a client that crashes leaves its last frame lit forever,
/// which on an OLED is exactly the burn-in the splash rules exist to avoid.
async fn watch_clients(connection: zbus::Connection, inner: Arc<Mutex<Inner>>) {
    let proxy = match fdo::DBusProxy::new(&connection).await {
        Ok(proxy) => proxy,
        Err(error) => {
            tracing::error!(%error, "cannot watch for client departure");
            return;
        }
    };
    let mut changes = match proxy.receive_name_owner_changed().await {
        Ok(stream) => stream,
        Err(error) => {
            tracing::error!(%error, "cannot watch for client departure");
            return;
        }
    };
    while let Some(signal) = changes.next().await {
        let Ok(args) = signal.args() else { continue };
        // A unique name losing its owner with no replacement means that
        // connection is gone.
        if !args.new_owner().is_none() {
            continue;
        }
        let name = args.name().to_string();
        let mut guard = inner.lock().await;
        if guard.client.as_deref() == Some(name.as_str()) {
            tracing::warn!(client = %name, "client disappeared from the bus");
            guard.client_gone();
        }
    }
}
