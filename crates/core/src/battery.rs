//! How full the battery is, guessed from its voltage. The board can measure nothing else:
//! neither the current nor whether the battery is being charged.

use std::time::Duration;

/// Voltage of a lithium cell in mV, and its charge in percent. Between 30 and 60 % the
/// voltage hardly changes, so the guess is only good to about 10 % there.
const CURVE: [(f32, f32); 12] = [
    (3300.0, 0.0),
    (3610.0, 5.0),
    (3690.0, 10.0),
    (3730.0, 20.0),
    (3770.0, 30.0),
    (3800.0, 40.0),
    (3840.0, 50.0),
    (3870.0, 60.0),
    (3950.0, 70.0),
    (4020.0, 80.0),
    (4110.0, 90.0),
    (4180.0, 100.0),
];
/// So much lower is the voltage while the display is on, and so much more with the full
/// backlight, in mV. Measured at 3.8 V with the USB cable in; without it, it may be more.
const LOAD: f32 = 20.0;
const BACKLIGHT: f32 = 68.0;
/// Anything else is not a battery.
const PLAUSIBLE: std::ops::RangeInclusive<i32> = 2500..=4500;
/// The voltage goes down while a lot of power is used, for example in a call, and up again
/// afterwards. It takes about this long to be believed.
const INERTIA: Duration = Duration::from_secs(180);
/// More would pretend to be exact.
const STEP: f32 = 5.0;
/// So far away from what is shown it has to be, or it would jump to and fro.
const LEAST_CHANGE: f32 = 4.0;

fn percent(mv: f32) -> f32 {
    let above = CURVE.partition_point(|(voltage, _)| *voltage <= mv);
    match (above.checked_sub(1).map(|i| CURVE[i]), CURVE.get(above)) {
        (Some((v0, p0)), Some((v1, p1))) => p0 + (p1 - p0) * (mv - v0) / (v1 - v0),
        (None, _) => 0.0,
        (_, None) => 100.0,
    }
}

/// Turns measurements into the number on the screen.
#[derive(Debug, Default)]
pub struct Gauge {
    /// The voltage that is believed, and when it was last measured.
    mean: Option<(f32, Duration)>,
    shown: Option<f32>,
}

impl Gauge {
    /// What to show in percent after this measurement in mV with this brightness in percent;
    /// `now` counts from any start. `None` if there is no battery.
    pub fn measured(&mut self, mv: i32, brightness: i32, now: Duration) -> Option<u32> {
        if !PLAUSIBLE.contains(&mv) {
            *self = Self::default();
            return None;
        }
        // As if nobody used it: that is what the curve is for.
        let mv = mv as f32 + LOAD + BACKLIGHT * brightness as f32 / 100.0;
        let mean = self.mean.map_or(mv, |(mean, before)| {
            // After a long time, like a night, only the new one counts.
            let passed = now.saturating_sub(before).as_secs_f32();
            mean + (mv - mean) * passed / (passed + INERTIA.as_secs_f32())
        });
        self.mean = Some((mean, now));
        let exact = percent(mean);
        let stays = self.shown.filter(|s| (s - exact).abs() < LEAST_CHANGE);
        let shown = stays.unwrap_or_else(|| (exact / STEP).round() * STEP);
        self.shown = Some(shown);
        Some(shown as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Measures with the backlight almost off, `mv` being the voltage without any load.
    fn measure(gauge: &mut Gauge, mv: i32, seconds: u64) -> Option<u32> {
        gauge.measured(mv - LOAD as i32, 0, Duration::from_secs(seconds))
    }

    #[test]
    fn more_voltage_is_never_less_charge() {
        let all: Vec<f32> = (3000..4400).map(|mv| percent(mv as f32)).collect();
        assert!(all.is_sorted());
        assert_eq!((all[0], all[1399]), (0.0, 100.0));
        for (mv, expected) in CURVE {
            assert_eq!(percent(mv), expected);
        }
        assert_eq!(percent(3820.0), 45.0);
    }

    #[test]
    fn without_a_battery_there_is_nothing_to_show() {
        let mut gauge = Gauge::default();
        for mv in [-5, 0, 300, 5100] {
            assert_eq!(measure(&mut gauge, mv, 0), None);
        }
        assert_eq!(measure(&mut gauge, 3840, 10), Some(50));
        // It is pulled out, and a full one put in.
        assert_eq!(measure(&mut gauge, 0, 20), None);
        assert_eq!(measure(&mut gauge, 4200, 30), Some(100));
    }

    #[test]
    fn the_first_measurement_counts_at_once_and_a_dip_does_not() {
        let mut gauge = Gauge::default();
        assert_eq!(measure(&mut gauge, 3950, 0), Some(70));
        // Half a minute of hard work.
        for t in [10, 20, 30] {
            assert_eq!(measure(&mut gauge, 3850, t), Some(70));
        }
        // It stays like that.
        let after = (4..200).map(|i| measure(&mut gauge, 3850, 10 * i));
        let after: Vec<_> = after.flatten().collect();
        assert!(after.is_sorted_by(|a, b| a >= b), "{after:?}");
        assert_eq!(after.last(), Some(&55));
    }

    #[test]
    fn a_night_later_only_the_new_voltage_counts() {
        let mut gauge = Gauge::default();
        assert_eq!(measure(&mut gauge, 4180, 0), Some(100));
        assert_eq!(measure(&mut gauge, 3770, 8 * 3600), Some(30));
    }

    #[test]
    fn noise_does_not_move_the_number() {
        let mut gauge = Gauge::default();
        // 3858 mV is 56 %: between two steps.
        let noise = [-9, 7, 0, 9, -7];
        let shown = (0..500).map(|i| measure(&mut gauge, 3858 + noise[i % 5], 20 * i as u64));
        let mut shown: Vec<_> = shown.collect();
        shown.dedup();
        assert_eq!(shown.len(), 1, "{shown:?}");
    }

    #[test]
    fn the_brightness_makes_no_difference() {
        // What the display measured one after the other.
        for (mv, brightness) in [(3809, 100), (3874, 5), (3808, 100)] {
            let mut gauge = Gauge::default();
            let shown = gauge.measured(mv, brightness, Duration::ZERO).unwrap();
            assert!((60..=65).contains(&shown), "{shown} at {brightness} %");
        }
    }
}
