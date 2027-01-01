//! The Wi-Fi connection: joining and leaving networks for the API, and the
//! two ways to set it up at the device, Easy Connect and a network of our
//! own. wpa_supplicant does the radio work and keeps the networks;
//! systemd-networkd does the addresses, for both `wlan0` and `setup0`.

mod portal;
mod supplicant;

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use libretouch_control_ipc::{WifiNetwork, WifiStatus, wifi};
use libretouch_ctrl_core::{Event, OperationId, WifiSetupMethod, WifiSetupView};
use rand::RngExt as _;
use thiserror::Error;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::config::WifiConfig;
use crate::coordinator::CoordinatorHandle;
use portal::Portal;
use supplicant::{Connection, Security, field, hex, scan_results, unescape};

/// The interface of the setup network; `30-libretouch-setup.network` gives it
/// [`portal::ADDRESS`] and a DHCP server.
const SETUP_INTERFACE: &str = "setup0";
const SETUP_SSID: &str = "libretouch-setup";
/// The sign-in page, for phones that do not open it by themselves.
const SETUP_URL: &str = "http://192.0.2.1";
const SETUP_FREQUENCY: u32 = 2412;
/// Channel 6 in the 2.4 GHz band, as Easy Connect writes and as MHz.
const LISTEN_CHANNEL: &str = "81/6";
const LISTEN_FREQUENCY: u32 = 2437;

const RECONNECT: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_secs(5);
const SCAN_TIMEOUT: Duration = Duration::from_secs(12);
const JOIN_TIMEOUT: Duration = Duration::from_secs(30);
const ACCESS_POINT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the display keeps the good news. The setup network stays up as
/// long, so the phone on it still gets its answer.
const CONNECTED_SHOWN: Duration = Duration::from_secs(10);
const FAILED_SHOWN: Duration = Duration::from_secs(6);

#[derive(Debug, Error)]
pub enum WifiError {
    #[error("Wi-Fi is not available")]
    Unavailable,
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Failed(String),
}

impl From<io::Error> for WifiError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

type Reply<T> = oneshot::Sender<Result<T, WifiError>>;

#[derive(Debug)]
enum Request {
    Scan(Reply<Vec<WifiNetwork>>),
    Join {
        ssid: String,
        password: String,
        hidden: bool,
        reply: Reply<()>,
    },
    Forget {
        ssid: String,
        reply: Reply<()>,
    },
    SetCountry {
        country: String,
        reply: Reply<()>,
    },
    StartSetup {
        operation: OperationId,
        method: Option<WifiSetupMethod>,
    },
    StopSetup {
        operation: OperationId,
    },
}

#[derive(Clone, Debug)]
pub struct WifiHandle {
    requests: mpsc::Sender<Request>,
    status: watch::Receiver<WifiStatus>,
}

impl WifiHandle {
    /// A handle for a daemon without Wi-Fi: always unavailable.
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            requests: mpsc::channel(1).0,
            status: watch::channel(WifiStatus::default()).1,
        }
    }

    #[must_use]
    pub fn status(&self) -> watch::Receiver<WifiStatus> {
        self.status.clone()
    }

    async fn ask<T>(&self, request: impl FnOnce(Reply<T>) -> Request) -> Result<T, WifiError> {
        let (sender, receiver) = oneshot::channel();
        self.requests
            .send(request(sender))
            .await
            .map_err(|_| WifiError::Unavailable)?;
        receiver.await.map_err(|_| WifiError::Unavailable)?
    }

    pub async fn scan(&self) -> Result<Vec<WifiNetwork>, WifiError> {
        self.ask(Request::Scan).await
    }

    /// Join a network and remember it. Returns once connected; a network
    /// that cannot be joined is not kept.
    pub async fn join(
        &self,
        ssid: String,
        password: String,
        hidden: bool,
    ) -> Result<(), WifiError> {
        check_credentials(&ssid, &password)?;
        self.ask(|reply| Request::Join {
            ssid,
            password,
            hidden,
            reply,
        })
        .await
    }

    pub async fn forget(&self, ssid: String) -> Result<(), WifiError> {
        self.ask(|reply| Request::Forget { ssid, reply }).await
    }

    pub async fn set_country(&self, country: String) -> Result<(), WifiError> {
        if country.len() != 2 || !country.bytes().all(|byte| byte.is_ascii_uppercase()) {
            return Err(WifiError::Invalid(
                "the country must be two capital letters, such as DE".into(),
            ));
        }
        self.ask(|reply| Request::SetCountry { country, reply })
            .await
    }

    pub async fn start_setup(
        &self,
        operation: OperationId,
        method: Option<WifiSetupMethod>,
    ) -> bool {
        self.requests
            .send(Request::StartSetup { operation, method })
            .await
            .is_ok()
    }

    pub async fn stop_setup(&self, operation: OperationId) {
        let _ = self.requests.send(Request::StopSetup { operation }).await;
    }
}

fn check_credentials(ssid: &str, password: &str) -> Result<(), WifiError> {
    let invalid = |text: &str| Err(WifiError::Invalid(text.into()));
    if ssid.is_empty() || ssid.len() > 32 || ssid.chars().any(char::is_control) {
        return invalid("a network name has 1 to 32 bytes");
    }
    if !password.is_empty()
        && (!(8..=63).contains(&password.len())
            || !password.bytes().all(|byte| (0x20..0x7f).contains(&byte)))
    {
        return invalid("a Wi-Fi password has 8 to 63 letters, digits or symbols");
    }
    Ok(())
}

pub fn spawn(config: WifiConfig) -> (WifiHandle, WifiTask) {
    let (requests, receiver) = mpsc::channel(8);
    let (publish, status) = watch::channel(WifiStatus::default());
    (
        WifiHandle {
            requests: requests.clone(),
            status: status.clone(),
        },
        WifiTask {
            config,
            own: requests.downgrade(),
            requests: receiver,
            status: publish,
        },
    )
}

/// The worker, not yet running: it needs the coordinator, which in turn
/// needs the handle.
#[derive(Debug)]
pub struct WifiTask {
    config: WifiConfig,
    /// For the sign-in page. Weak, so that the worker ends with its callers.
    own: mpsc::WeakSender<Request>,
    requests: mpsc::Receiver<Request>,
    status: watch::Sender<WifiStatus>,
}

impl WifiTask {
    pub fn start(self, coordinator: CoordinatorHandle) {
        tokio::spawn(self.run(coordinator));
    }

    async fn run(mut self, coordinator: CoordinatorHandle) {
        loop {
            match Worker::open(&self.config, &coordinator, &self.status, &self.own).await {
                Ok(mut worker) => {
                    tracing::info!(interface = %self.config.interface, "Wi-Fi is available");
                    let result = worker.serve(&mut self.requests).await;
                    worker.end_setup().await;
                    match result {
                        Ok(()) => return,
                        Err(error) => tracing::warn!(%error, "lost wpa_supplicant"),
                    }
                }
                Err(error) => tracing::debug!(%error, "wpa_supplicant is not reachable"),
            }
            self.status.send_replace(WifiStatus::default());
            // Not reachable: say so instead of letting callers wait.
            let retry = tokio::time::sleep(RECONNECT);
            tokio::pin!(retry);
            loop {
                tokio::select! {
                    () = &mut retry => break,
                    request = self.requests.recv() => match request {
                        None => return,
                        // Dropping the reply reports it unavailable.
                        Some(Request::StartSetup { operation, .. }) => {
                            let _ = coordinator.send(Event::WifiSetupClosed { operation }).await;
                        }
                        Some(_) => {}
                    }
                }
            }
        }
    }
}

/// The setup network's interface, removed when setup ends.
#[derive(Debug)]
struct AccessPoint {
    events: Connection,
    /// The sign-in page, open as long as the network.
    _portal: Option<Portal>,
    join_code: String,
    /// Phones on the network.
    stations: usize,
}

#[derive(Debug)]
struct Setup {
    operation: OperationId,
    /// `None` while the device shows its menu.
    method: Option<WifiSetupMethod>,
    /// When setup ends by itself.
    ends: Instant,
    /// When to give up on the network a phone sent, or to stop showing that
    /// it failed.
    retry_at: Option<Instant>,
    /// Credentials arrived; the next connection is theirs.
    joining: bool,
    access_point: Option<AccessPoint>,
}

struct Worker<'a> {
    config: &'a WifiConfig,
    coordinator: &'a CoordinatorHandle,
    status: &'a watch::Sender<WifiStatus>,
    own: &'a mpsc::WeakSender<Request>,
    control: Connection,
    events: Connection,
    setup: Option<Setup>,
}

/// What a wait inside a request ended with.
enum Joined {
    Yes,
    WrongPassword,
    NotFound,
    No,
}

impl<'a> Worker<'a> {
    async fn open(
        config: &'a WifiConfig,
        coordinator: &'a CoordinatorHandle,
        status: &'a watch::Sender<WifiStatus>,
        own: &'a mpsc::WeakSender<Request>,
    ) -> io::Result<Self> {
        let socket = config.control_dir.join(&config.interface);
        let control = Connection::open(&socket, &config.socket_dir)?;
        control.request("PING").await?;
        let events = Connection::attach(&socket, &config.socket_dir).await?;
        // For passwords of WPA3 networks, both ways of deriving the key.
        control.command("SET sae_pwe 2").await?;
        // Easy Connect: store the network received, and join it.
        control.command("SET dpp_config_processing 2").await?;
        let worker = Self {
            config,
            coordinator,
            status,
            own,
            control,
            events,
            setup: None,
        };
        // A setup network left behind by a previous run of this daemon.
        worker.remove_access_point().await;
        worker.refresh().await?;
        Ok(worker)
    }

    /// Runs until wpa_supplicant goes away (an error) or the daemon stops.
    async fn serve(&mut self, requests: &mut mpsc::Receiver<Request>) -> io::Result<()> {
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let deadline = self.setup.as_ref().map(|setup| {
                setup
                    .retry_at
                    .map_or(setup.ends, |retry| retry.min(setup.ends))
            });
            let access_point = self
                .setup
                .as_ref()
                .and_then(|setup| setup.access_point.as_ref());
            tokio::select! {
                request = requests.recv() => match request {
                    Some(request) => self.handle(request).await?,
                    None => return Ok(()),
                },
                event = self.events.event() => {
                    let event = event?;
                    self.on_event(&event).await?;
                }
                event = async { access_point.unwrap().events.event().await },
                    if access_point.is_some() =>
                {
                    let event = event?;
                    self.on_access_point_event(&event).await;
                }
                () = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)),
                    if deadline.is_some() => self.on_setup_deadline().await?,
                // The address arrives without an event of wpa_supplicant's,
                // and a dead wpa_supplicant is only noticed by asking.
                _ = tick.tick() => self.refresh().await?,
            }
        }
    }

    async fn handle(&mut self, request: Request) -> io::Result<()> {
        match request {
            Request::Scan(reply) => {
                self.pause_listening().await;
                let result = self.scan().await;
                self.resume_listening().await;
                let _ = reply.send(result);
            }
            Request::Join {
                ssid,
                password,
                hidden,
                reply,
            } => {
                self.pause_listening().await;
                let result = self.join(&ssid, &password, hidden).await;
                if self.setup.is_some() {
                    if result.is_ok() {
                        self.setup_succeeded().await;
                    } else {
                        self.resume_listening().await;
                    }
                }
                let _ = reply.send(result);
                self.refresh().await?;
            }
            Request::Forget { ssid, reply } => {
                let _ = reply.send(self.forget(&ssid).await);
                self.refresh().await?;
            }
            Request::SetCountry { country, reply } => {
                let result = async {
                    self.control
                        .command(&format!("SET country {country}"))
                        .await?;
                    self.control.command("SAVE_CONFIG").await
                };
                let _ = reply.send(result.await.map_err(Into::into));
                self.refresh().await?;
            }
            Request::StartSetup { operation, method } => self.start_setup(operation, method).await,
            Request::StopSetup { operation } => {
                if self
                    .setup
                    .as_ref()
                    .is_some_and(|setup| setup.operation == operation)
                {
                    self.end_setup().await;
                }
            }
        }
        Ok(())
    }

    /// Publish the connection's state if it changed.
    async fn refresh(&self) -> io::Result<()> {
        let reply = self.control.request("STATUS").await?;
        let country = self.control.request("GET country").await?;
        let country = country.trim();
        let state = match field(&reply, "wpa_state") {
            Some("COMPLETED") => wifi::CONNECTED,
            Some(
                "ASSOCIATING" | "ASSOCIATED" | "AUTHENTICATING" | "4WAY_HANDSHAKE"
                | "GROUP_HANDSHAKE",
            ) => wifi::CONNECTING,
            _ => wifi::DISCONNECTED,
        };
        let text = |key| field(&reply, key).unwrap_or_default();
        let connected = state == wifi::CONNECTED;
        let current = WifiStatus {
            state: state.into(),
            ssid: unescape(text("ssid"))
                .filter(|_| state != wifi::DISCONNECTED)
                .unwrap_or_default(),
            address: if connected { text("ip_address") } else { "" }.into(),
            country: if country.len() == 2 && country != "00" {
                country.into()
            } else {
                String::new()
            },
        };
        self.status.send_if_modified(|published| {
            let changed = *published != current;
            *published = current;
            changed
        });
        Ok(())
    }

    async fn saved(&self) -> io::Result<Vec<(u32, String)>> {
        Ok(supplicant::networks(
            &self.control.request("LIST_NETWORKS").await?,
        ))
    }

    async fn scan(&mut self) -> Result<Vec<WifiNetwork>, WifiError> {
        // Busy means that a scan is running already, which will do.
        let reply = self.control.request("SCAN").await?;
        if !matches!(reply.trim(), "OK" | "FAIL-BUSY") {
            return Err(WifiError::Failed("the scan did not start".into()));
        }
        let deadline = Instant::now() + SCAN_TIMEOUT;
        while let Ok(event) = tokio::time::timeout_at(deadline, self.events.event()).await {
            let event = event?;
            if event.starts_with("CTRL-EVENT-SCAN-RESULTS") {
                break;
            }
            if event.starts_with("CTRL-EVENT-SCAN-FAILED") {
                return Err(WifiError::Failed("the scan failed".into()));
            }
            self.on_event(&event).await?;
        }
        let results = scan_results(&self.control.request("SCAN_RESULTS").await?);
        let saved = self.saved().await?;
        let mut networks: Vec<WifiNetwork> = results
            .into_iter()
            .filter(|result| result.ssid != SETUP_SSID)
            .map(|result| WifiNetwork {
                saved: saved.iter().any(|(_, ssid)| *ssid == result.ssid),
                ssid: result.ssid,
                signal: result.signal,
                security: match result.security {
                    Security::Open => wifi::OPEN,
                    Security::Password => wifi::PASSWORD,
                    Security::Unsupported => wifi::UNSUPPORTED,
                }
                .into(),
            })
            .collect();
        for (_, ssid) in saved {
            if !networks.iter().any(|network| network.ssid == ssid) {
                networks.push(WifiNetwork {
                    ssid,
                    signal: 0,
                    security: wifi::PASSWORD.into(),
                    saved: true,
                });
            }
        }
        Ok(networks)
    }

    async fn join(&mut self, ssid: &str, password: &str, hidden: bool) -> Result<(), WifiError> {
        let previous = self.saved().await?;
        let id: u32 = self
            .control
            .request("ADD_NETWORK")
            .await?
            .trim()
            .parse()
            .map_err(|_| WifiError::Failed("cannot add a network".into()))?;
        let result = match self.configure(id, ssid, password, hidden).await {
            Ok(()) => self.wait_joined(id).await,
            Err(error) => Err(error),
        };
        let failure = match result {
            Ok(Joined::Yes) => {
                // The new entry replaces an older one of the same name.
                for (old, _) in previous.iter().filter(|(_, name)| name == ssid) {
                    self.control
                        .command(&format!("REMOVE_NETWORK {old}"))
                        .await?;
                }
                self.control.command("ENABLE_NETWORK all").await?;
                self.control.command("SAVE_CONFIG").await?;
                return Ok(());
            }
            Ok(Joined::WrongPassword) => WifiError::Invalid("the password is wrong".into()),
            Ok(Joined::NotFound) => WifiError::Failed(format!("\"{ssid}\" was not found")),
            Ok(Joined::No) => WifiError::Failed(format!("\"{ssid}\" did not let us in")),
            Err(error) => error.into(),
        };
        // Back to where we were.
        let _ = self.control.command(&format!("REMOVE_NETWORK {id}")).await;
        let _ = self.control.command("ENABLE_NETWORK all").await;
        if !previous.is_empty() {
            let _ = self.control.command("REASSOCIATE").await;
        }
        Err(failure)
    }

    async fn configure(&self, id: u32, ssid: &str, password: &str, hidden: bool) -> io::Result<()> {
        let mut settings = vec![format!("ssid {}", hex(ssid))];
        if password.is_empty() {
            settings.push("key_mgmt NONE".into());
        } else {
            settings.push("key_mgmt WPA-PSK WPA-PSK-SHA256 SAE".into());
            settings.push("ieee80211w 1".into());
            settings.push(format!("psk \"{password}\""));
        }
        if hidden {
            settings.push("scan_ssid 1".into());
        }
        for setting in settings {
            self.control
                .command(&format!("SET_NETWORK {id} {setting}"))
                .await?;
        }
        self.control.command(&format!("SELECT_NETWORK {id}")).await
    }

    async fn wait_joined(&mut self, id: u32) -> io::Result<Joined> {
        let deadline = Instant::now() + JOIN_TIMEOUT;
        let own = format!("id={id} ");
        let mut missed = 0;
        while let Ok(event) = tokio::time::timeout_at(deadline, self.events.event()).await {
            let event = event?;
            if event.starts_with("CTRL-EVENT-CONNECTED") {
                // The old network may still have been coming up.
                let status = self.control.request("STATUS").await?;
                if field(&status, "id") == Some(id.to_string().as_str()) {
                    return Ok(Joined::Yes);
                }
            } else if event.starts_with("CTRL-EVENT-SSID-TEMP-DISABLED")
                && event.contains(&own)
                && event.contains("reason=WRONG_KEY")
            {
                return Ok(Joined::WrongPassword);
            } else if event.starts_with("CTRL-EVENT-NETWORK-NOT-FOUND") {
                missed += 1;
                if missed == 3 {
                    return Ok(Joined::NotFound);
                }
            }
        }
        Ok(if missed > 0 {
            Joined::NotFound
        } else {
            Joined::No
        })
    }

    async fn forget(&self, ssid: &str) -> Result<(), WifiError> {
        let ids: Vec<u32> = self
            .saved()
            .await?
            .into_iter()
            .filter_map(|(id, name)| (name == ssid).then_some(id))
            .collect();
        if ids.is_empty() {
            return Err(WifiError::Invalid("this network is not saved".into()));
        }
        for id in ids {
            self.control
                .command(&format!("REMOVE_NETWORK {id}"))
                .await?;
        }
        self.control.command("SAVE_CONFIG").await?;
        Ok(())
    }

    // --- setup at the device ----------------------------------------------

    async fn show(&self, view: WifiSetupView) {
        if let Some(setup) = &self.setup {
            let operation = setup.operation;
            let _ = self
                .coordinator
                .send(Event::WifiSetupChanged { operation, view })
                .await;
        }
    }

    async fn start_setup(&mut self, operation: OperationId, method: Option<WifiSetupMethod>) {
        self.end_setup().await;
        tracing::info!(?method, "Wi-Fi setup started");
        self.setup = Some(Setup {
            operation,
            method,
            ends: Instant::now() + Duration::from_secs(self.config.setup_seconds),
            retry_at: None,
            joining: false,
            access_point: None,
        });
        self.offer().await;
    }

    /// Show the code of the current method, and be ready for it.
    async fn offer(&mut self) {
        let Some(method) = self.setup.as_ref().and_then(|setup| setup.method) else {
            return;
        };
        let result = match method {
            WifiSetupMethod::EasyConnect => self.listen().await,
            WifiSetupMethod::Network => self.open_access_point().await,
        };
        match result {
            Ok(view) => self.show(view).await,
            Err(error) => {
                tracing::warn!(%error, ?method, "Wi-Fi setup is not possible");
                self.show(WifiSetupView::Failed {
                    reason: "Not possible".into(),
                })
                .await;
                if let Some(setup) = &mut self.setup {
                    setup.ends = Instant::now() + FAILED_SHOWN;
                    setup.retry_at = None;
                }
            }
        }
    }

    async fn listen(&self) -> io::Result<WifiSetupView> {
        // Looking for a saved network that is out of reach takes the radio
        // off the channel the phone will call on.
        let status = self.control.request("STATUS").await?;
        if field(&status, "wpa_state") != Some("COMPLETED") {
            self.control.command("DISCONNECT").await?;
        }
        let _ = self.control.request("DPP_BOOTSTRAP_REMOVE *").await;
        let id = self
            .control
            .request(&format!(
                "DPP_BOOTSTRAP_GEN type=qrcode chan={LISTEN_CHANNEL}"
            ))
            .await?;
        let id: u32 = id
            .trim()
            .parse()
            .map_err(|_| io::Error::other("no Easy Connect key"))?;
        let uri = self
            .control
            .request(&format!("DPP_BOOTSTRAP_GET_URI {id}"))
            .await?;
        if !uri.starts_with("DPP:") {
            return Err(io::Error::other("no Easy Connect code"));
        }
        self.control
            .command(&format!("DPP_LISTEN {LISTEN_FREQUENCY} role=enrollee"))
            .await?;
        Ok(WifiSetupView::EasyConnect {
            uri: uri.trim().into(),
        })
    }

    /// Whether the radio is waiting for a phone's Easy Connect call.
    fn listening(&self) -> bool {
        self.setup.as_ref().is_some_and(|setup| {
            setup.method == Some(WifiSetupMethod::EasyConnect)
                && !setup.joining
                && setup.retry_at.is_none()
        })
    }

    /// Listening keeps the radio, and everything else waits for it.
    async fn pause_listening(&self) {
        if self.listening() {
            let _ = self.control.request("DPP_STOP_LISTEN").await;
        }
    }

    /// Listen again, for the code already shown.
    async fn resume_listening(&self) {
        if self.listening() {
            let _ = self
                .control
                .request(&format!("DPP_LISTEN {LISTEN_FREQUENCY} role=enrollee"))
                .await;
        }
    }

    fn socket(&self, name: &str) -> PathBuf {
        self.config.control_dir.join(name)
    }

    async fn remove_access_point(&self) {
        if let Ok(global) = Connection::open(&self.socket("global"), &self.config.socket_dir) {
            let _ = global
                .request(&format!("INTERFACE_REMOVE {SETUP_INTERFACE}"))
                .await;
        }
    }

    async fn open_access_point(&mut self) -> io::Result<WifiSetupView> {
        let global = Connection::open(&self.socket("global"), &self.config.socket_dir)?;
        // Name, configuration file, driver, control socket, driver
        // parameters, bridge, "create", type.
        global
            .command(&format!(
                "INTERFACE_ADD {SETUP_INTERFACE}\t\tnl80211\tDIR={} GROUP={}\t\t\tcreate\tap",
                self.config.control_dir.display(),
                self.config.control_group,
            ))
            .await?;
        let socket = self.socket(SETUP_INTERFACE);
        let control = Connection::open(&socket, &self.config.socket_dir)?;
        let events = Connection::attach(&socket, &self.config.socket_dir).await?;
        let password = setup_password();
        let id = control.request("ADD_NETWORK").await?;
        let id = id.trim();
        for setting in [
            format!("ssid {}", hex(SETUP_SSID)),
            "mode 2".into(),
            "key_mgmt WPA-PSK".into(),
            "proto RSN".into(),
            "pairwise CCMP".into(),
            format!("frequency {SETUP_FREQUENCY}"),
            format!("psk \"{password}\""),
        ] {
            control
                .command(&format!("SET_NETWORK {id} {setting}"))
                .await?;
        }
        control.command(&format!("SELECT_NETWORK {id}")).await?;
        tokio::time::timeout(ACCESS_POINT_TIMEOUT, async {
            while !events.event().await?.starts_with("AP-ENABLED") {}
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(|_| io::Error::other("the setup network did not start"))??;
        let join_code = format!("WIFI:T:WPA;S:{SETUP_SSID};P:{password};;");
        let portal = self.own.upgrade().map(|requests| {
            Portal::open(WifiHandle {
                requests,
                status: self.status.subscribe(),
            })
        });
        if let Some(setup) = &mut self.setup {
            setup.access_point = Some(AccessPoint {
                events,
                _portal: portal,
                join_code: join_code.clone(),
                stations: 0,
            });
        }
        Ok(WifiSetupView::JoinNetwork { code: join_code })
    }

    async fn on_access_point_event(&mut self, event: &str) {
        let Some(setup) = &mut self.setup else { return };
        let Some(access_point) = &mut setup.access_point else {
            return;
        };
        let joined = event.starts_with("AP-STA-CONNECTED");
        if joined {
            access_point.stations += 1;
        } else if event.starts_with("AP-STA-DISCONNECTED") {
            access_point.stations = access_point.stations.saturating_sub(1);
        } else {
            return;
        }
        // Once connected, the good news stays until setup closes.
        if setup.joining {
            return;
        }
        let view = if access_point.stations > 0 {
            WifiSetupView::OpenApp {
                url: SETUP_URL.into(),
            }
        } else {
            WifiSetupView::JoinNetwork {
                code: access_point.join_code.clone(),
            }
        };
        self.show(view).await;
    }

    async fn on_event(&mut self, event: &str) -> io::Result<()> {
        if event.starts_with("CTRL-EVENT-CONNECTED") || event.starts_with("CTRL-EVENT-DISCONNECTED")
        {
            self.refresh().await?;
        }
        let Some(setup) = &mut self.setup else {
            return Ok(());
        };
        if setup.method != Some(WifiSetupMethod::EasyConnect) {
            return Ok(());
        }
        if event.starts_with("DPP-CONF-RECEIVED") {
            tracing::info!("received a network over Easy Connect");
            setup.joining = true;
            setup.retry_at = Some(Instant::now() + JOIN_TIMEOUT);
            self.show(WifiSetupView::Connecting).await;
        } else if setup.joining && event.starts_with("CTRL-EVENT-CONNECTED") {
            self.control.command("SAVE_CONFIG").await?;
            self.setup_succeeded().await;
        } else if !setup.joining
            && (event.starts_with("DPP-FAIL")
                || event.starts_with("DPP-CONF-FAILED")
                || event.starts_with("DPP-NOT-COMPATIBLE"))
        {
            tracing::warn!(event, "Easy Connect failed");
            self.setup_failed("Phone gave up").await;
        }
        Ok(())
    }

    async fn setup_succeeded(&mut self) {
        let ssid = match self.control.request("STATUS").await {
            Ok(status) => field(&status, "ssid").and_then(unescape),
            Err(_) => None,
        }
        .unwrap_or_default();
        tracing::info!("Wi-Fi is set up");
        if let Some(setup) = &mut self.setup {
            setup.joining = true;
            setup.retry_at = None;
            setup.ends = Instant::now() + CONNECTED_SHOWN;
        }
        self.show(WifiSetupView::Connected { ssid }).await;
    }

    async fn setup_failed(&mut self, reason: &str) {
        if let Some(setup) = &mut self.setup {
            setup.joining = false;
            setup.retry_at = Some(Instant::now() + FAILED_SHOWN);
        }
        self.show(WifiSetupView::Failed {
            reason: reason.into(),
        })
        .await;
    }

    async fn on_setup_deadline(&mut self) -> io::Result<()> {
        let now = Instant::now();
        let Some(setup) = &mut self.setup else {
            return Ok(());
        };
        if setup.ends <= now {
            let operation = setup.operation;
            self.end_setup().await;
            let _ = self
                .coordinator
                .send(Event::WifiSetupClosed { operation })
                .await;
        } else if setup.joining {
            self.setup_failed("No connection").await;
        } else {
            setup.retry_at = None;
            self.offer().await;
        }
        Ok(())
    }

    async fn end_setup(&mut self) {
        let Some(setup) = self.setup.take() else {
            return;
        };
        tracing::info!("Wi-Fi setup ended");
        match setup.method {
            None => {}
            Some(WifiSetupMethod::EasyConnect) => {
                let _ = self.control.request("DPP_STOP_LISTEN").await;
                let _ = self.control.request("DPP_BOOTSTRAP_REMOVE *").await;
                let connected = matches!(
                    self.control.request("STATUS").await,
                    Ok(status) if field(&status, "wpa_state") == Some("COMPLETED")
                );
                if !connected {
                    let _ = self.control.request("RECONNECT").await;
                }
            }
            Some(WifiSetupMethod::Network) => {
                drop(setup.access_point);
                self.remove_access_point().await;
            }
        }
    }
}

/// Ten characters that cannot be mistaken for each other, about 49 bits:
/// for a network that exists for minutes.
fn setup_password() -> String {
    const LETTERS: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let mut random = rand::rng();
    (0..10)
        .map(|_| char::from(LETTERS[random.random_range(0..LETTERS.len())]))
        .collect()
}

#[cfg(test)]
mod tests;
