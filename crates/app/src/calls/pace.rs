//! How many pictures of our own there is time for. Without tasks and hardware.

use std::time::{Duration, Instant};

/// Pictures per second, best first.
pub(super) const RATES: [u32; 3] = [15, 10, 5];
/// So often it is decided. Long enough to see what the last change has done.
const PERIOD: Duration = Duration::from_secs(3);
/// So long all has to go well before we try more.
const FIRST_TRY: Duration = Duration::from_secs(15);
/// It takes twice as long after each time that this went wrong, up to here.
const LAST_TRY: Duration = Duration::from_secs(240);

/// Our own pictures are the first to give way when sound or the picture of the others
/// come too late.
pub(super) struct Pace {
    /// Of `RATES`.
    step: usize,
    since: Instant,
    /// Since when all goes well.
    good: Instant,
    patience: Duration,
    /// The last change was one to more pictures.
    tried: bool,
}

impl Pace {
    pub fn new(now: Instant) -> Self {
        Self {
            step: 0,
            since: now,
            good: now,
            patience: FIRST_TRY,
            tried: false,
        }
    }

    pub fn rate(&self) -> u32 {
        RATES[self.step]
    }

    /// `late`: whether something came too late since the last time this returned true.
    /// Returns whether there is another rate now.
    pub fn step(&mut self, now: Instant, late: impl FnOnce() -> bool) -> bool {
        if now - self.since < PERIOD {
            return false;
        }
        self.since = now;
        let before = self.step;
        if late() {
            self.good = now;
            if self.tried {
                self.patience = (self.patience * 2).min(LAST_TRY);
            }
            self.step = (self.step + 1).min(RATES.len() - 1);
            self.tried = false;
        } else if now - self.good >= self.patience && self.step > 0 {
            self.good = now;
            self.step -= 1;
            self.tried = true;
        }
        self.step != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rate every 3 s, when more than `enough` pictures per second are too many.
    fn rates(pace: &mut Pace, start: Instant, count: u32, enough: u32) -> Vec<u32> {
        let mut rates = Vec::new();
        for i in 1..=count {
            let rate = pace.rate();
            pace.step(start + PERIOD * i, || rate > enough);
            rates.push(pace.rate());
        }
        rates
    }

    #[test]
    fn it_gives_way_quickly_and_comes_back_slowly() {
        let start = Instant::now();
        let mut pace = Pace::new(start);
        assert_eq!(rates(&mut pace, start, 3, 5), [10, 5, 5]);
        let start = start + PERIOD * 3;
        let back = rates(&mut pace, start, 12, 15);
        assert_eq!(back, [5, 5, 5, 10, 10, 10, 10, 10, 15, 15, 15, 15]);
    }

    #[test]
    fn it_does_not_try_all_the_time() {
        let start = Instant::now();
        let mut pace = Pace::new(start);
        let rates = rates(&mut pace, start, 400, 10);
        let tries = rates.iter().filter(|rate| **rate == 15).count();
        // 20 minutes.
        assert!((4..10).contains(&tries), "{tries}");
        assert!(!rates.contains(&5));
    }

    #[test]
    fn it_only_asks_once_in_a_while() {
        let start = Instant::now();
        let mut pace = Pace::new(start);
        assert!(!pace.step(start + PERIOD / 2, || unreachable!()));
        assert!(!pace.step(start + PERIOD, || false));
        assert!(pace.step(start + PERIOD * 2, || true));
    }
}
