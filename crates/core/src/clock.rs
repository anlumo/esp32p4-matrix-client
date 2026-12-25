//! Times as people read them, in Central European time.

const DAYS: [&str; 7] = [
    "Montag",
    "Dienstag",
    "Mittwoch",
    "Donnerstag",
    "Freitag",
    "Samstag",
    "Sonntag",
];
const MONTHS: [&str; 12] = [
    "Januar",
    "Februar",
    "März",
    "April",
    "Mai",
    "Juni",
    "Juli",
    "August",
    "September",
    "Oktober",
    "November",
    "Dezember",
];
const DAY: i64 = 86_400;

struct Local {
    /// Days since 1970.
    day: i64,
    minutes: i64,
}

impl Local {
    fn new(ms: u64) -> Self {
        let utc = (ms / 1000) as i64;
        let local = utc + if is_summer(utc) { 7200 } else { 3600 };
        Self {
            day: local.div_euclid(DAY),
            minutes: local.rem_euclid(DAY) / 60,
        }
    }

    fn time(&self) -> String {
        format!("{:02}:{:02}", self.minutes / 60, self.minutes % 60)
    }

    fn weekday(&self) -> &'static str {
        // 1970-01-01 was a Thursday.
        DAYS[(self.day + 3).rem_euclid(7) as usize]
    }
}

/// Year, month and day of the month from days since 1970.
fn date(days: i64) -> (i64, usize, i64) {
    // Howard Hinnant's algorithm: years start in March, eras have 400 years.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month as usize, doy - (153 * mp + 2) / 5 + 1)
}

/// From the last Sunday of March to the last Sunday of October, 01:00 UTC.
fn is_summer(utc: i64) -> bool {
    let days = utc.div_euclid(DAY);
    let (_, month, day) = date(days);
    match month {
        4..=9 => true,
        3 | 10 => {
            let weekday = (days + 4).rem_euclid(7); // Sunday is 0
            let last_sunday = {
                let later = day + (7 - weekday) % 7;
                later + (31 - later).div_euclid(7) * 7
            };
            let changed = match day.cmp(&last_sunday) {
                std::cmp::Ordering::Less => false,
                std::cmp::Ordering::Equal => utc.rem_euclid(DAY) >= 3600,
                std::cmp::Ordering::Greater => true,
            };
            changed == (month == 3)
        }
        _ => false,
    }
}

/// "14:05"
pub fn time_text(ms: u64) -> String {
    Local::new(ms).time()
}

/// Whether two times are on the same day.
pub fn same_day(a: u64, b: u64) -> bool {
    Local::new(a).day == Local::new(b).day
}

/// Short, for the list of rooms: the time, "Gestern", the weekday or the date.
pub fn short_text(ms: u64, now: u64) -> String {
    let local = Local::new(ms);
    match Local::new(now).day - local.day {
        0 => local.time(),
        1 => "Gestern".into(),
        2..=6 => local.weekday()[..2].into(),
        _ => {
            let (year, month, day) = date(local.day);
            format!("{day:02}.{month:02}.{:02}", year % 100)
        }
    }
}

/// Heading above the messages of a day.
pub fn day_text(ms: u64, now: u64) -> String {
    let (local, today) = (Local::new(ms), Local::new(now));
    match today.day - local.day {
        0 => return "Heute".into(),
        1 => return "Gestern".into(),
        _ => {}
    }
    let (year, month, day) = date(local.day);
    let text = format!("{}, {day}. {}", local.weekday(), MONTHS[month - 1]);
    if year == date(today.day).0 {
        text
    } else {
        format!("{text} {year}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-24 16:07:47 UTC, a Thursday
    const NOW: u64 = 1_798_128_467_000;
    const HOUR: u64 = 3_600_000;

    #[test]
    fn winter_and_summer() {
        assert_eq!(time_text(NOW), "17:07");
        // 2026-07-01 12:00 UTC
        assert_eq!(time_text(1_782_907_200_000), "14:00");
        // The changes of 2026: March 29 and October 25, 01:00 UTC.
        let spring = 1_774_746_000_000;
        assert_eq!(time_text(spring - 60_000), "01:59");
        assert_eq!(time_text(spring), "03:00");
        let autumn = 1_792_890_000_000;
        assert_eq!(time_text(autumn - 60_000), "02:59");
        assert_eq!(time_text(autumn), "02:00");
    }

    #[test]
    fn dates_in_words() {
        assert_eq!(day_text(NOW, NOW), "Heute");
        assert_eq!(day_text(NOW - 24 * HOUR, NOW), "Gestern");
        assert_eq!(day_text(NOW - 48 * HOUR, NOW), "Dienstag, 22. Dezember");
        assert_eq!(
            day_text(1_709_208_000_000, NOW),
            "Donnerstag, 29. Februar 2024"
        );
    }

    #[test]
    fn short_dates() {
        assert_eq!(short_text(NOW - HOUR, NOW), "16:07");
        // Yesterday begins at midnight, not 24 hours ago.
        assert_eq!(short_text(NOW - 18 * HOUR, NOW), "Gestern");
        assert_eq!(short_text(NOW - 72 * HOUR, NOW), "Mo");
        assert_eq!(short_text(NOW - 240 * HOUR, NOW), "14.12.26");
        // A clock that is behind must not break anything.
        assert_eq!(short_text(NOW, 0), "24.12.26");
    }
}
