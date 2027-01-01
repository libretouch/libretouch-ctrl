use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use libretouch_ctrl_core::{DeviceState, Effect, Policy};
use tokio::net::UnixDatagram;

use super::*;
use crate::ports::EffectDispatcher;

/// A wpa_supplicant with one network in range, `Home`, password
/// `correct horse`.
#[derive(Debug, Default)]
struct Fake {
    commands: Mutex<Vec<String>>,
    /// Saved networks: id, name, password.
    networks: Mutex<Vec<(u32, String, String)>>,
    current: Mutex<Option<u32>>,
}

impl Fake {
    fn answer(&self, command: &str) -> (String, Vec<&'static str>) {
        self.commands.lock().unwrap().push(command.into());
        let ok = |events: &[&'static str]| ("OK\n".to_owned(), events.to_vec());
        let mut networks = self.networks.lock().unwrap();
        let mut current = self.current.lock().unwrap();
        let words: Vec<&str> = command.splitn(4, ' ').collect();
        match words.as_slice() {
            ["STATUS"] => {
                let text = current.map_or("wpa_state=DISCONNECTED\n".into(), |id| {
                    let name = &networks.iter().find(|n| n.0 == id).unwrap().1;
                    format!("ssid={name}\nid={id}\nwpa_state=COMPLETED\nip_address=10.0.0.7\n")
                });
                (text, vec![])
            }
            ["GET", "country"] => ("DE".into(), vec![]),
            ["ADD_NETWORK"] => {
                let id = networks.iter().map(|n| n.0 + 1).max().unwrap_or(0);
                networks.push((id, String::new(), String::new()));
                (format!("{id}\n"), vec![])
            }
            ["SET_NETWORK", id, key_and_value @ ..] => {
                let id: u32 = id.parse().unwrap();
                let network = networks.iter_mut().find(|n| n.0 == id).unwrap();
                match key_and_value {
                    ["ssid", value] => {
                        let bytes = (0..value.len()).step_by(2);
                        network.1 = bytes
                            .map(|at| {
                                char::from(u8::from_str_radix(&value[at..at + 2], 16).unwrap())
                            })
                            .collect();
                    }
                    ["psk", value] => network.2 = value.trim_matches('"').into(),
                    _ => {}
                }
                ok(&[])
            }
            ["SELECT_NETWORK", id] => {
                let id: u32 = id.parse().unwrap();
                let network = networks.iter().find(|n| n.0 == id).unwrap();
                match (network.1.as_str(), network.2.as_str()) {
                    ("Home", "correct horse") => {
                        *current = Some(id);
                        ok(&["<3>CTRL-EVENT-CONNECTED - Connection completed"])
                    }
                    ("Home", _) => ok(&[
                        "<3>CTRL-EVENT-SSID-TEMP-DISABLED id=1 ssid=\"Home\" auth_failures=1 \
                         duration=10 reason=WRONG_KEY",
                        "<3>CTRL-EVENT-SSID-TEMP-DISABLED id=0 ssid=\"Home\" auth_failures=1 \
                         duration=10 reason=WRONG_KEY",
                    ]),
                    _ => ok(&["<3>CTRL-EVENT-NETWORK-NOT-FOUND"; 3]),
                }
            }
            ["REMOVE_NETWORK", id] => {
                let id: u32 = id.parse().unwrap();
                networks.retain(|n| n.0 != id);
                if *current == Some(id) {
                    *current = None;
                }
                ok(&[])
            }
            ["LIST_NETWORKS"] => {
                let lines = networks
                    .iter()
                    .map(|n| format!("{}\t{}\tany\t\n", n.0, n.1));
                let header = "network id / ssid / bssid / flags\n".to_owned();
                (header + &lines.collect::<String>(), vec![])
            }
            ["SCAN"] => ok(&["<3>CTRL-EVENT-SCAN-RESULTS "]),
            ["SCAN_RESULTS"] => (
                "bssid / frequency / signal level / flags / ssid\n\
                 00:00:00:00:00:01\t2412\t-40\t[WPA2-PSK-CCMP][ESS]\tHome\n"
                    .into(),
                vec![],
            ),
            ["DPP_BOOTSTRAP_GEN", ..] => ("1".into(), vec![]),
            ["DPP_BOOTSTRAP_GET_URI", ..] => ("DPP:C:81/6;V:2;K:abc;;".into(), vec![]),
            _ => ok(&[]),
        }
    }

    /// Serve one control socket.
    async fn serve(self: Arc<Self>, socket: Arc<UnixDatagram>, listener: Arc<Mutex<Vec<PathBuf>>>) {
        let mut buffer = vec![0; 4096];
        loop {
            let (length, from) = socket.recv_from(&mut buffer).await.unwrap();
            let from = from.as_pathname().unwrap().to_owned();
            let command = String::from_utf8_lossy(&buffer[..length]).into_owned();
            if command == "ATTACH" {
                listener.lock().unwrap().push(from.clone());
            }
            let (reply, events) = self.answer(&command);
            let _ = socket.send_to(reply.as_bytes(), &from).await;
            let listeners = listener.lock().unwrap().clone();
            for event in events {
                for to in &listeners {
                    let _ = socket.send_to(event.as_bytes(), to).await;
                }
            }
        }
    }
}

/// Runs the setup effects against the worker, as the real ports do.
#[derive(Debug)]
struct Forwarder(WifiHandle);

#[async_trait]
impl EffectDispatcher for Forwarder {
    async fn execute(&self, effect: Effect, _state: DeviceState) -> Vec<Event> {
        match effect {
            Effect::StartWifiSetup { operation, method } => {
                self.0.start_setup(operation, method).await;
            }
            Effect::StopWifiSetup { operation } => self.0.stop_setup(operation).await,
            _ => {}
        }
        Vec::new()
    }
}

struct Rig {
    fake: Arc<Fake>,
    wifi: WifiHandle,
    coordinator: CoordinatorHandle,
    socket: Arc<UnixDatagram>,
    listeners: Arc<Mutex<Vec<PathBuf>>>,
    dir: PathBuf,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Rig {
    async fn start() -> Self {
        let dir = std::env::temp_dir().join(format!("lt-wifi-{:x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = Arc::new(Fake::default());
        let listeners = Arc::default();
        let socket = Arc::new(UnixDatagram::bind(dir.join("wlan0")).unwrap());
        tokio::spawn(Arc::clone(&fake).serve(Arc::clone(&socket), Arc::clone(&listeners)));
        let (wifi, task) = spawn(WifiConfig {
            enabled: true,
            control_dir: dir.clone(),
            socket_dir: dir.clone(),
            ..WifiConfig::default()
        });
        let (coordinator, _task) =
            crate::coordinator::spawn(16, Policy::default(), Arc::new(Forwarder(wifi.clone())));
        task.start(coordinator.clone());
        let mut status = wifi.status();
        status
            .wait_for(|status| !status.state.is_empty())
            .await
            .unwrap();
        Self {
            fake,
            wifi,
            coordinator,
            socket,
            listeners,
            dir,
        }
    }

    async fn emit(&self, event: &str) {
        let listeners = self.listeners.lock().unwrap().clone();
        for to in listeners {
            let _ = self.socket.send_to(event.as_bytes(), to).await;
        }
    }

    async fn shown(&self, wanted: fn(&WifiSetupView) -> bool) {
        let mut state = self.coordinator.subscribe();
        tokio::time::timeout(
            Duration::from_secs(5),
            state.wait_for(|state| {
                state
                    .wifi_setup
                    .as_ref()
                    .is_some_and(|setup| wanted(&setup.view))
            }),
        )
        .await
        .expect("the display follows")
        .unwrap();
    }
}

#[tokio::test]
async fn joining_keeps_only_networks_that_work() {
    let rig = Rig::start().await;
    let networks = rig.wifi.scan().await.unwrap();
    assert_eq!(networks.len(), 1);
    assert!(!networks[0].saved);

    let join = |ssid: &str, password: &str| rig.wifi.join(ssid.into(), password.into(), false);
    let wrong = join("Home", "wrong horse").await.unwrap_err();
    assert!(matches!(wrong, WifiError::Invalid(_)), "{wrong}");
    let absent = join("Away", "correct horse").await.unwrap_err();
    assert_eq!(absent.to_string(), "\"Away\" was not found");
    assert!(rig.fake.networks.lock().unwrap().is_empty());

    join("Home", "correct horse").await.unwrap();
    // Joining again replaces the entry instead of adding one.
    join("Home", "correct horse").await.unwrap();
    assert_eq!(rig.fake.networks.lock().unwrap().len(), 1);
    let mut status = rig.wifi.status();
    let status = status
        .wait_for(|status| status.state == wifi::CONNECTED)
        .await
        .unwrap()
        .clone();
    assert_eq!(
        (status.ssid.as_str(), status.address.as_str()),
        ("Home", "10.0.0.7")
    );

    rig.wifi.forget("Home".into()).await.unwrap();
    assert!(rig.wifi.forget("Home".into()).await.is_err());
}

#[tokio::test]
async fn bad_credentials_never_reach_wpa_supplicant() {
    let rig = Rig::start().await;
    for (ssid, password) in [
        ("", "correct horse"),
        ("Home", "short"),
        ("Home", "line\nbreak in it"),
        ("a name that is longer than thirty-two bytes", ""),
    ] {
        let result = rig.wifi.join(ssid.into(), password.into(), false).await;
        assert!(matches!(result, Err(WifiError::Invalid(_))));
    }
    assert!(rig.wifi.set_country("de".into()).await.is_err());
    let commands = rig.fake.commands.lock().unwrap();
    assert!(!commands.iter().any(|command| command == "ADD_NETWORK"));
}

#[tokio::test]
async fn easy_connect_shows_the_code_and_then_the_network() {
    let rig = Rig::start().await;
    rig.coordinator
        .send(Event::DisplayPresented {
            revision: 0,
            blank: false,
            result: Ok(()),
        })
        .await
        .unwrap();
    rig.coordinator
        .command(
            libretouch_ctrl_core::Command::BeginWifiSetup,
            libretouch_ctrl_core::CommandOrigin::Keypad,
        )
        .await
        .unwrap();
    // The second entry of the menu.
    rig.coordinator
        .command(
            libretouch_ctrl_core::Command::AdjustVolume(
                libretouch_ctrl_core::VolumeDirection::Down,
            ),
            libretouch_ctrl_core::CommandOrigin::Keypad,
        )
        .await
        .unwrap();
    rig.coordinator
        .command(
            libretouch_ctrl_core::Command::SelectSource("aux".into()),
            libretouch_ctrl_core::CommandOrigin::Keypad,
        )
        .await
        .unwrap();
    rig.shown(|view| matches!(view, WifiSetupView::EasyConnect { .. }))
        .await;

    // The app looking for networks gets the radio, and gives it back.
    rig.wifi.scan().await.unwrap();
    {
        let commands = rig.fake.commands.lock().unwrap();
        let radio: Vec<_> = commands
            .iter()
            .map(|command| command.split(' ').next().unwrap())
            .filter(|verb| matches!(*verb, "DPP_LISTEN" | "DPP_STOP_LISTEN" | "SCAN"))
            .collect();
        assert_eq!(
            radio,
            ["DPP_LISTEN", "DPP_STOP_LISTEN", "SCAN", "DPP_LISTEN"]
        );
    }

    // The phone sends the network; wpa_supplicant stores and joins it.
    rig.emit("<3>DPP-CONF-RECEIVED ").await;
    rig.shown(|view| matches!(view, WifiSetupView::Connecting))
        .await;
    rig.fake
        .networks
        .lock()
        .unwrap()
        .push((0, "Home".into(), String::new()));
    *rig.fake.current.lock().unwrap() = Some(0);
    rig.emit("<3>CTRL-EVENT-CONNECTED - Connection completed")
        .await;
    rig.shown(|view| matches!(view, WifiSetupView::Connected { ssid } if ssid == "Home"))
        .await;
    let commands = rig.fake.commands.lock().unwrap();
    assert!(commands.iter().any(|command| command == "SAVE_CONFIG"));
}
