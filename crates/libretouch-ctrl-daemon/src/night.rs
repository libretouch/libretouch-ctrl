//! The clock of night mode: reports how far into the night it is.

use std::path::Path;
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use libretouch_ctrl_core::{Event, NightMode};

use crate::coordinator::CoordinatorHandle;

/// The time zone with an IANA name; UTC for an empty one.
///
/// The zones come with the program, since the system has none.
pub fn time_zone(name: &str) -> Option<TimeZone> {
    if name.is_empty() {
        return Some(TimeZone::UTC);
    }
    TimeZone::get(name).ok()
}

fn second_of_day(now: Timestamp, night: &NightMode) -> u32 {
    let time = now
        .to_zoned_datetime(time_zone(&night.time_zone).unwrap_or(TimeZone::UTC))
        .time();
    [time.hour(), time.minute(), time.second()]
        .into_iter()
        .fold(0, |sum, part| sum * 60 + u32::from(part.unsigned_abs()))
}

/// Exists once the clock was set from the network after booting. Until then it
/// may be far behind, because it stops while the device has no power.
const SYNCHRONIZED: &str = "/run/systemd/timesync/synchronized";

/// The level now; it is day while the time is not known.
fn level(night: &NightMode, now: Timestamp, synchronized: bool) -> (u8, Duration) {
    let (level, wait) = night.level_at(second_of_day(now, night));
    (if synchronized { level } else { 0 }, wait)
}

pub fn spawn(coordinator: CoordinatorHandle) {
    tokio::spawn(async move {
        let mut states = coordinator.subscribe();
        let mut reported = None;
        let mut synchronized = false;
        loop {
            let night = states.borrow_and_update().night.clone();
            synchronized = synchronized || Path::new(SYNCHRONIZED).exists();
            let (level, wait) = level(&night, Timestamp::now(), synchronized);
            if reported != Some(level) {
                if matches!((reported, level), (_, 0 | 100)) {
                    tracing::info!(level, "night mode");
                }
                if coordinator.send(Event::NightLevel(level)).await.is_err() {
                    return;
                }
                reported = Some(level);
            }
            // Other settings count at once, without a fade.
            let changed = states.wait_for(|state| state.night != night);
            if let Ok(Err(_)) = tokio::time::timeout(wait, changed).await {
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_day_until_the_clock_is_right() {
        let night = NightMode {
            enabled: true,
            ..NightMode::default()
        };
        let midnight = "2026-12-24T00:00:00Z".parse().unwrap();
        assert_eq!(level(&night, midnight, false).0, 0);
        assert_eq!(level(&night, midnight, true).0, 100);
    }

    #[test]
    fn the_time_of_day_is_that_of_the_time_zone() {
        let at = |time: &str, zone: &str| {
            let night = NightMode {
                time_zone: zone.into(),
                ..NightMode::default()
            };
            second_of_day(time.parse().unwrap(), &night)
        };
        assert_eq!(at("2026-12-24T21:30:05Z", ""), (21 * 60 + 30) * 60 + 5);
        assert_eq!(
            at("2026-12-24T21:30:05Z", "Europe/Berlin"),
            (22 * 60 + 30) * 60 + 5
        );
        assert_eq!(
            at("2026-07-24T21:30:05Z", "Europe/Berlin"),
            (23 * 60 + 30) * 60 + 5
        );
        assert!(time_zone("Europe/Nowhere").is_none());
    }
}
