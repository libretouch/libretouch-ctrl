use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use gpiod::{Active, Chip, EdgeDetect, Lines, Options, Output};
use libretouch_ctrl_core::{AdapterStatus, EffectError, Event, Subsystem};
use tokio::sync::mpsc;

use crate::config::AmplifierConfig;
use crate::coordinator::CoordinatorHandle;

const CONSUMER: &str = "libretouch-ctrl";

#[derive(Clone, Debug, Eq, PartialEq)]
struct LocatedLine {
    chip: PathBuf,
    offset: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum AmplifierError {
    #[error("GPIO line '{0}' was not found")]
    Missing(String),
    #[error("GPIO line '{name}' is ambiguous ({matches} matches)")]
    Duplicate { name: String, matches: usize },
    #[error("GPIO character-device operation failed: {0}")]
    Io(String),
    #[error("amplifier adapter lock is poisoned")]
    Poisoned,
}

pub struct GpiodAmplifier {
    config: AmplifierConfig,
    output: Mutex<Option<Arc<Lines<Output>>>>,
}

impl fmt::Debug for GpiodAmplifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GpiodAmplifier")
            .field("standby_line", &self.config.standby_line)
            .field("standby_active_high", &self.config.standby_active_high)
            .finish_non_exhaustive()
    }
}

impl GpiodAmplifier {
    #[must_use]
    pub fn new(config: AmplifierConfig) -> Self {
        Self {
            config,
            output: Mutex::new(None),
        }
    }

    fn set_standby_sync(&self, standby: bool) -> Result<(), AmplifierError> {
        let current = self
            .output
            .lock()
            .map_err(|_| AmplifierError::Poisoned)?
            .clone();
        if current.is_none() {
            let line = find_named_line(&self.config.standby_line)?;
            let chip = Chip::new(&line.chip).map_err(io_error)?;
            let options = Options::output([line.offset])
                .active(active(self.config.standby_active_high))
                .values([standby])
                .consumer(CONSUMER);
            let lines = Arc::new(chip.request_lines(options).map_err(io_error)?);
            *self.output.lock().map_err(|_| AmplifierError::Poisoned)? = Some(lines);
            return Ok(());
        }
        if let Some(lines) = current
            && let Err(error) = lines.set_values([standby])
        {
            let mut output = self.output.lock().map_err(|_| AmplifierError::Poisoned)?;
            if output
                .as_ref()
                .is_some_and(|stored| Arc::ptr_eq(stored, &lines))
            {
                *output = None;
            }
            return Err(io_error(error));
        }
        Ok(())
    }
}

#[async_trait]
pub trait AmplifierPort: fmt::Debug + Send + Sync + 'static {
    async fn set_standby(&self, standby: bool) -> Result<(), AmplifierError>;
}

#[async_trait]
impl AmplifierPort for GpiodAmplifier {
    async fn set_standby(&self, standby: bool) -> Result<(), AmplifierError> {
        self.set_standby_sync(standby)
    }
}

pub fn spawn_monitor(config: AmplifierConfig, coordinator: CoordinatorHandle) {
    let (sender, mut receiver) = mpsc::channel(16);
    let bridge = coordinator.clone();
    tokio::spawn(async move {
        while let Some(event) = receiver.recv().await {
            if bridge.send(event).await.is_err() {
                return;
            }
        }
    });

    let preflight = config.clone();
    let preflight_coordinator = coordinator;
    tokio::spawn(async move {
        let status = match preflight_lines(&preflight) {
            Ok(()) => AdapterStatus::Available,
            Err(error) => AdapterStatus::Unavailable(effect_error(error)),
        };
        let _ = preflight_coordinator
            .send(Event::AdapterStatus {
                subsystem: Subsystem::Amplifier,
                status,
            })
            .await;
    });

    if config.fault_line.is_some() {
        std::thread::Builder::new()
            .name("libretouch-ampfault".into())
            .spawn(move || monitor_fault(&config, &sender))
            .expect("spawn amplifier fault monitor");
    }
}

fn preflight_lines(config: &AmplifierConfig) -> Result<(), AmplifierError> {
    find_named_line(&config.standby_line)?;
    Ok(())
}

fn monitor_fault(config: &AmplifierConfig, sender: &mpsc::Sender<Event>) {
    let fault_name = config
        .fault_line
        .as_deref()
        .expect("fault monitor is only spawned with a configured line");
    loop {
        match open_fault(fault_name, config.fault_active_high) {
            Ok(mut lines) => {
                if sender
                    .blocking_send(Event::AdapterStatus {
                        subsystem: Subsystem::AmplifierFault,
                        status: AdapterStatus::Available,
                    })
                    .is_err()
                {
                    return;
                }
                match lines.get_values([false]) {
                    Ok([fault]) => {
                        if sender
                            .blocking_send(Event::AmplifierFaultObserved(fault))
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(error) => {
                        if send_unavailable(sender, io_error(error)).is_err() {
                            return;
                        }
                    }
                }
                while lines.read_event().is_ok() {
                    match lines.get_values([false]) {
                        Ok([fault]) => {
                            if sender
                                .blocking_send(Event::AmplifierFaultObserved(fault))
                                .is_err()
                            {
                                return;
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
            Err(error) => {
                if send_unavailable(sender, error).is_err() {
                    return;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(config.reconnect_milliseconds));
    }
}

fn send_unavailable(sender: &mpsc::Sender<Event>, error: AmplifierError) -> Result<(), ()> {
    sender
        .blocking_send(Event::AdapterStatus {
            subsystem: Subsystem::AmplifierFault,
            status: AdapterStatus::Unavailable(effect_error(error)),
        })
        .map_err(|_| ())
}

fn open_fault(name: &str, active_high: bool) -> Result<Lines<gpiod::Input>, AmplifierError> {
    let line = find_named_line(name)?;
    let chip = Chip::new(&line.chip).map_err(io_error)?;
    chip.request_lines(
        Options::input([line.offset])
            .active(active(active_high))
            .edge(EdgeDetect::Both)
            .consumer(CONSUMER),
    )
    .map_err(io_error)
}

fn find_named_line(name: &str) -> Result<LocatedLine, AmplifierError> {
    let devices = Chip::list_devices().map_err(io_error)?;
    let mut matches = Vec::new();
    for path in devices {
        let chip = Chip::new(&path).map_err(io_error)?;
        for offset in 0..chip.num_lines() {
            let info = chip.line_info(offset).map_err(io_error)?;
            if info.name == name {
                matches.push(LocatedLine {
                    chip: path.clone(),
                    offset,
                });
            }
        }
    }
    unique_line(name, matches)
}

fn unique_line(name: &str, matches: Vec<LocatedLine>) -> Result<LocatedLine, AmplifierError> {
    match matches.len() {
        0 => Err(AmplifierError::Missing(name.into())),
        1 => Ok(matches.into_iter().next().expect("one line exists")),
        count => Err(AmplifierError::Duplicate {
            name: name.into(),
            matches: count,
        }),
    }
}

fn active(active_high: bool) -> Active {
    if active_high {
        Active::High
    } else {
        Active::Low
    }
}

fn io_error(error: impl fmt::Display) -> AmplifierError {
    AmplifierError::Io(error.to_string())
}

pub fn effect_error(error: impl fmt::Display) -> EffectError {
    EffectError::unavailable(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(chip: &str, offset: u32) -> LocatedLine {
        LocatedLine {
            chip: PathBuf::from(chip),
            offset,
        }
    }

    #[test]
    fn unique_named_line_accepts_exactly_one_match() {
        assert_eq!(
            unique_line("amp_enable", vec![line("/dev/gpiochip2", 11)]).unwrap(),
            line("/dev/gpiochip2", 11)
        );
    }

    #[test]
    fn named_line_rejects_missing_and_duplicate_matches() {
        assert!(matches!(
            unique_line("amp_enable", Vec::new()),
            Err(AmplifierError::Missing(_))
        ));
        assert!(matches!(
            unique_line("amp_enable", vec![line("a", 1), line("b", 2)]),
            Err(AmplifierError::Duplicate { matches: 2, .. })
        ));
    }

    #[test]
    fn logical_polarity_is_delegated_to_abi_v2_configuration() {
        assert_eq!(active(true), Active::High);
        assert_eq!(active(false), Active::Low);
    }
}
