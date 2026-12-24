//! Night mode: between two times of the day the display is darker and the
//! speaker quieter.

use std::time::Duration;

use serde::{Deserialize, Serialize};

const DAY_MINUTES: u16 = 24 * 60;
const DAY_SECONDS: u32 = DAY_MINUTES as u32 * 60;

/// How often the time is looked at while nothing is due. The clock can be set
/// at any time, and is wrong until the network is up.
const LOOK_AGAIN: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NightMode {
    pub enabled: bool,
    /// When it begins and ends, in minutes after midnight. Both are the
    /// beginning of a fade.
    pub start: u16,
    pub end: u16,
    /// How many minutes a fade takes.
    pub fade: u16,
    /// The display's brightness at night, in percent of the usual one.
    pub brightness: u8,
    /// What full volume stands for at night, in percent.
    pub volume: u8,
    /// The IANA name, such as `Europe/Berlin`; UTC while empty.
    pub time_zone: String,
}

impl Default for NightMode {
    fn default() -> Self {
        Self {
            enabled: false,
            start: 22 * 60,
            end: 7 * 60,
            fade: 10,
            brightness: 50,
            volume: 70,
            time_zone: String::new(),
        }
    }
}

impl NightMode {
    /// Whether every value is in range. Whether there is such a time zone is
    /// for the caller to find out.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.start < DAY_MINUTES
            && self.end < DAY_MINUTES
            && self.start != self.end
            && (1..=60).contains(&self.fade)
            && (1..=100).contains(&self.brightness)
            && (10..=100).contains(&self.volume)
            && self.time_zone.len() <= crate::MAX_DEVICE_NAME_BYTES
    }

    /// How far into the night it is at a time of the day, in percent: 0 by day
    /// and 100 at night. Also how long until this has to be asked again.
    ///
    /// It depends on nothing but the time, so a restart changes nothing.
    #[must_use]
    pub fn level_at(&self, second_of_day: u32) -> (u8, Duration) {
        if !self.enabled || !self.is_valid() {
            return (0, LOOK_AGAIN);
        }
        let start = u32::from(self.start) * 60;
        let end = u32::from(self.end) * 60;
        let fade = u32::from(self.fade) * 60;
        let from = |earlier: u32, later: u32| (later + DAY_SECONDS - earlier) % DAY_SECONDS;
        let now = second_of_day % DAY_SECONDS;
        let (since_start, since_end) = (from(start, now), from(end, now));
        let length = from(start, end);

        let rising = if since_start < length {
            since_start.min(fade)
        } else {
            0
        };
        // A night shorter than the fade ends before it is complete.
        let falling = length.min(fade).saturating_sub(since_end);
        let level = rising.max(falling) * 100 / fade;

        let wait = if since_start < fade || since_end < fade {
            Duration::from_secs(fade.into()) / 100
        } else {
            let next = from(now, start).min(from(now, end));
            LOOK_AGAIN.min(Duration::from_secs(next.into()))
        };
        (u8::try_from(level).unwrap_or(100), wait)
    }

    /// The display's brightness in percent, `level` percent into the night.
    #[must_use]
    pub fn brightness_at(&self, level: u8) -> u8 {
        let darker = u16::from(100 - self.brightness.min(100)) * u16::from(level.min(100)) / 100;
        100 - u8::try_from(darker).unwrap_or(100)
    }

    /// What full volume stands for, `level` percent into the night.
    #[must_use]
    pub fn max_volume_at(&self, level: u8) -> f64 {
        let quieter = u32::from(100 - self.volume.min(100)) * u32::from(level.min(100));
        f64::from(10_000 - quieter) / 10_000.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn night() -> NightMode {
        NightMode {
            enabled: true,
            fade: 10,
            ..NightMode::default()
        }
    }

    const fn at(hour: u32, minute: u32) -> u32 {
        (hour * 60 + minute) * 60
    }

    #[test]
    fn the_night_fades_in_and_out_across_midnight() {
        let level = |time| night().level_at(time).0;
        assert_eq!(level(at(12, 0)), 0);
        assert_eq!(level(at(22, 0) - 1), 0);
        assert_eq!(level(at(22, 5)), 50);
        assert_eq!(level(at(22, 10)), 100);
        assert_eq!(level(at(0, 0)), 100);
        assert_eq!(level(at(7, 0)), 100);
        assert_eq!(level(at(7, 5)), 50);
        assert_eq!(level(at(7, 10)), 0);
    }

    #[test]
    fn every_level_of_a_fade_is_met() {
        let mut time = Duration::from_secs(at(22, 0).into());
        for level in 0..100 {
            let (now, wait) = night().level_at(u32::try_from(time.as_secs()).unwrap());
            assert_eq!(now, level);
            time += wait;
        }
        assert_eq!(time, Duration::from_secs(at(22, 10).into()));
    }

    #[test]
    fn the_beginning_is_not_missed() {
        let wait = |time| night().level_at(time).1;
        assert_eq!(wait(at(12, 0)), Duration::from_secs(30));
        assert_eq!(wait(at(22, 0) - 7), Duration::from_secs(7));
        assert_eq!(wait(at(7, 0) - 1), Duration::from_secs(1));
    }

    #[test]
    fn a_night_shorter_than_its_fade_never_jumps() {
        let short = NightMode {
            start: 60,
            end: 65,
            ..night()
        };
        let levels: Vec<u8> = (at(0, 59)..at(1, 12))
            .map(|time| short.level_at(time).0)
            .collect();
        assert_eq!(levels.iter().max(), Some(&50));
        assert!(levels.windows(2).all(|pair| pair[0].abs_diff(pair[1]) <= 1));
        assert_eq!((levels[0], levels.last()), (0, Some(&0)));
    }

    #[test]
    fn brightness_and_volume_follow_the_level() {
        let night = NightMode {
            brightness: 20,
            volume: 60,
            ..night()
        };
        assert_eq!([0, 50, 100].map(|l| night.brightness_at(l)), [100, 60, 20]);
        for (level, volume) in [(0, 1.0), (50, 0.8), (100, 0.6)] {
            assert!((night.max_volume_at(level) - volume).abs() < 1e-9);
        }
    }

    #[test]
    fn nothing_happens_while_it_is_off_or_makes_no_sense() {
        let off = NightMode {
            enabled: false,
            ..night()
        };
        let empty = NightMode {
            end: 22 * 60,
            ..night()
        };
        assert_eq!(off.level_at(at(0, 0)).0, 0);
        assert!(!empty.is_valid());
        assert_eq!(empty.level_at(at(0, 0)).0, 0);
    }
}
