//! How many pictures of our own there is time for. Without tasks and hardware.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Pictures per second, best first.
pub(super) const RATES: [u32; 3] = [15, 10, 5];
/// Fewer only when the sound suffers.
const LEAST_FOR_PICTURES: usize = 1;
/// So often it is decided. Long enough to see what the last change has done.
const PERIOD: Duration = Duration::from_secs(3);
/// One gap in the sound can come from anything. A second one within this time counts.
const TOGETHER: Duration = Duration::from_secs(30);
/// As many buffers of 5 ms in one period count at once.
const MANY_GAPS: u32 = 4;
/// So long all has to go well before we try more.
const FIRST_TRY: Duration = Duration::from_secs(15);
/// It takes twice as long after each time that this went wrong, up to here. When it went
/// well for longer than that, the reason must have been another one.
const LAST_TRY: Duration = Duration::from_secs(60);

/// What came too late since somebody asked the last time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Late {
    /// Buffers of 5 ms that were missing in the sound, in both directions.
    pub gaps: u32,
    /// There was no time for all pictures of the others, or for the encryption of ours.
    pub pictures: bool,
}

/// Our own pictures are the first to give way when sound or the picture of the others
/// come too late.
pub(super) struct Pace {
    /// Of `RATES`.
    step: usize,
    since: Instant,
    /// Since when all goes well.
    good: Instant,
    patience: Duration,
    /// When we went to more pictures, if that was the last change.
    tried: Option<Instant>,
    /// When there were gaps in the sound.
    gaps: VecDeque<Instant>,
}

impl Pace {
    pub fn new(now: Instant) -> Self {
        Self {
            step: 0,
            since: now,
            good: now,
            patience: FIRST_TRY,
            tried: None,
            gaps: VecDeque::new(),
        }
    }

    pub fn rate(&self) -> u32 {
        RATES[self.step]
    }

    /// `late`: called when it is time to decide. Returns whether there is another rate now.
    pub fn step(&mut self, now: Instant, late: impl FnOnce() -> Late) -> bool {
        if now - self.since < PERIOD {
            return false;
        }
        self.since = now;
        let (before, late) = (self.step, late());
        let least = if self.sound_suffers(now, late.gaps) {
            RATES.len() - 1
        } else if late.pictures {
            LEAST_FOR_PICTURES
        } else {
            0
        };
        if least > 0 {
            self.good = now;
            if let Some(at) = self.tried.take() {
                self.patience = match now - at {
                    time if time > LAST_TRY => FIRST_TRY,
                    _ => (self.patience * 2).min(LAST_TRY),
                };
            }
            if self.step < least {
                self.step += 1;
            }
        } else if now - self.good >= self.patience && self.step > 0 {
            self.good = now;
            self.step -= 1;
            self.tried = Some(now);
        }
        self.step != before
    }

    fn sound_suffers(&mut self, now: Instant, gaps: u32) -> bool {
        if gaps == 0 {
            return false;
        }
        self.gaps.retain(|at| now - *at <= TOGETHER);
        self.gaps.push_back(now);
        let suffers = gaps >= MANY_GAPS || self.gaps.len() > 1;
        if suffers {
            // Each change needs new reasons.
            self.gaps.clear();
        }
        suffers
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINE: Late = Late {
        gaps: 0,
        pictures: false,
    };
    const PICTURES: Late = Late {
        gaps: 0,
        pictures: true,
    };

    fn gaps(gaps: u32) -> Late {
        Late { gaps, ..FINE }
    }

    /// Decides every 3 s.
    struct Call {
        pace: Pace,
        now: Instant,
    }

    impl Call {
        fn new() -> Self {
            let now = Instant::now();
            let pace = Pace::new(now);
            Self { pace, now }
        }

        /// The rate after each decision. `late` gets the rate before it.
        fn rates(&mut self, count: u32, late: impl Fn(u32) -> Late) -> Vec<u32> {
            let mut rates = Vec::new();
            for _ in 0..count {
                self.now += PERIOD;
                let rate = self.pace.rate();
                self.pace.step(self.now, || late(rate));
                rates.push(self.pace.rate());
            }
            rates
        }
    }

    #[test]
    fn it_gives_way_quickly_and_comes_back_slowly() {
        let mut call = Call::new();
        assert_eq!(call.rates(3, |_| gaps(20)), [10, 5, 5]);
        let back = call.rates(12, |_| FINE);
        assert_eq!(back, [5, 5, 5, 5, 10, 10, 10, 10, 10, 15, 15, 15]);
    }

    #[test]
    fn pictures_of_the_others_never_cost_more_than_a_third_of_ours() {
        let mut call = Call::new();
        assert_eq!(call.rates(3, |_| PICTURES), [10, 10, 10]);
        // Nor do they bring back what the sound needs.
        assert_eq!(call.rates(1, |_| gaps(20)), [5]);
        assert_eq!(call.rates(2, |_| PICTURES), [5, 5]);
    }

    #[test]
    fn a_single_gap_does_not_count() {
        let mut call = Call::new();
        for _ in 0..10 {
            assert_eq!(call.rates(1, |_| gaps(1)), [15]);
            assert_eq!(call.rates(11, |_| FINE), [15; 11]);
        }
        assert_eq!(call.rates(2, |_| gaps(1)), [15, 10]);
        // The next step needs two again.
        assert_eq!(call.rates(2, |_| gaps(1)), [10, 5]);
    }

    #[test]
    fn it_does_not_try_all_the_time() {
        let mut call = Call::new();
        let too_many = |rate| if rate > 10 { PICTURES } else { FINE };
        // 20 minutes.
        let rates = call.rates(400, too_many);
        let tries = rates.iter().filter(|rate| **rate == 15).count();
        assert!((15..25).contains(&tries), "{tries}");
        assert!(!rates.contains(&5));
    }

    #[test]
    fn it_tries_again_soon_after_a_long_good_time() {
        let mut call = Call::new();
        let too_many = |rate| if rate > 10 { PICTURES } else { FINE };
        call.rates(100, too_many);
        call.rates(60, |_| FINE);
        assert_eq!(call.rates(1, |_| PICTURES), [10]);
        assert_eq!(call.rates(5, |_| FINE), [10, 10, 10, 10, 15]);
    }

    #[test]
    fn it_only_asks_once_in_a_while() {
        let start = Instant::now();
        let mut pace = Pace::new(start);
        assert!(!pace.step(start + PERIOD / 2, || unreachable!()));
        assert!(!pace.step(start + PERIOD, || FINE));
        assert!(pace.step(start + PERIOD * 2, || PICTURES));
    }
}
