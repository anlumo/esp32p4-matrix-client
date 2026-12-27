//! Sleeping: the display is dark until somebody writes or calls, touches it, or presses
//! the button again. It begins with the button, or when nobody has used the display for
//! some minutes.

use std::time::Duration;

use crate::quiet::{allowed, Cause};

/// Contacts bounce, and a PC that opens the serial port can pull the pin for a moment.
const SHORTEST: Duration = Duration::from_millis(30);
/// A PC can hold the pin as long as its port is open.
const LONGEST: Duration = Duration::from_secs(2);
/// The contacts also bounce at the end.
const PAUSE: Duration = Duration::from_millis(150);
/// Whoever touches the glass so soon after the display has woken up has not seen yet what is
/// on it. It can be the second half of a double tap, or a call can just have come in.
const UNSEEN: Duration = Duration::from_millis(500);

/// Finds short presses in the level of the pin.
#[derive(Debug, Default)]
pub struct Button {
    /// It was released once since the start. Before that, somebody holds it for the
    /// bootloader.
    ready: bool,
    down_since: Option<Duration>,
    pressed_at: Option<Duration>,
}

impl Button {
    /// The level at this time. True at the end of a short press.
    pub fn step(&mut self, down: bool, now: Duration) -> bool {
        if down {
            if self.ready {
                self.down_since.get_or_insert(now);
            }
            return false;
        }
        self.ready = true;
        let Some(since) = self.down_since.take() else {
            return false;
        };
        let again = self.pressed_at.is_some_and(|at| since < at + PAUSE);
        let pressed = !again && (SHORTEST..=LONGEST).contains(&(now - since));
        if pressed {
            self.pressed_at = Some(now);
        }
        pressed
    }
}

/// The one place that decides whether the display sleeps.
#[derive(Debug, Clone, Copy, Default)]
pub struct Sleep {
    asleep: bool,
    /// When the display was last of use to somebody.
    used: Duration,
    /// When it woke up.
    woke: Option<Duration>,
    finger: Finger,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum Finger {
    #[default]
    None,
    /// It touches what is on the screen.
    Counts,
    /// It has nothing to do with the screen until it is lifted.
    Ignored,
}

impl Sleep {
    pub fn is_asleep(self) -> bool {
        self.asleep
    }

    /// `call`: there is a call on the screen, or it rings.
    pub fn press(&mut self, call: bool, now: Duration) {
        if self.asleep {
            self.end(now);
        } else if !call {
            self.begin();
        }
        self.used = now;
    }

    /// A finger is on the glass, or not any more. True if that is meant for what is on the
    /// screen. A new one ends the sleep, and does nothing else.
    pub fn touch(&mut self, down: bool, now: Duration) -> bool {
        let before = self.finger;
        if !down {
            self.finger = Finger::None;
            return before != Finger::Ignored;
        }
        if before == Finger::None {
            let unseen = self.woke.is_some_and(|woke| now < woke + UNSEEN);
            self.finger = match self.asleep || unseen {
                true => Finger::Ignored,
                false => Finger::Counts,
            };
            if self.asleep {
                self.end(now);
            }
            self.used = now;
        }
        self.finger == Finger::Counts
    }

    fn begin(&mut self) {
        self.asleep = true;
        // One that is still there must not end the sleep.
        if self.finger == Finger::Counts {
            self.finger = Finger::Ignored;
        }
    }

    fn end(&mut self, now: Duration) {
        self.asleep = false;
        self.woke = Some(now);
    }

    /// Somebody touches the display, or there is a call.
    pub fn keep_awake(&mut self, now: Duration) {
        self.used = now;
    }

    /// True if it falls asleep, because nobody has used it for so long. `None` is never.
    pub fn idle(&mut self, limit: Option<Duration>, now: Duration) -> bool {
        let is_over = limit.is_some_and(|limit| now.saturating_sub(self.used) >= limit);
        let tired = !self.asleep && is_over;
        if tired {
            self.begin();
        }
        tired
    }

    /// Something happened. True if that ends the sleep. If it is awake, it stays so for the
    /// whole time again: a message right before the end would be overlooked in the dark.
    pub fn wake(&mut self, cause: Cause, do_not_disturb: bool, now: Duration) -> bool {
        if !allowed(cause, do_not_disturb).wake {
            return false;
        }
        self.used = now;
        let wakes = self.asleep;
        if wakes {
            self.end(now);
        }
        wakes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Times in ms at which the level changes, down first. Looks every 10 ms.
    fn presses(button: &mut Button, changes: &[u64], end: u64) -> Vec<u64> {
        let is_down = |now| changes.iter().filter(|&&at| at <= now).count() % 2 == 1;
        (0..end)
            .step_by(10)
            .filter(|&now| button.step(is_down(now), Duration::from_millis(now)))
            .collect()
    }

    #[test]
    fn a_short_press_counts_once_when_it_ends() {
        let mut button = Button::default();
        assert_eq!(presses(&mut button, &[100, 250], 1000), [250]);
        // Bouncing at both ends.
        let bouncing = [100, 110, 120, 250, 260, 300];
        assert_eq!(presses(&mut Button::default(), &bouncing, 1000), [250]);
        let twice = [100, 250, 600, 700];
        assert_eq!(presses(&mut Button::default(), &twice, 1000), [250, 700]);
    }

    #[test]
    fn a_pc_at_the_serial_port_does_not_press_it() {
        // A moment while the port is opened, and as long as it is open.
        assert!(presses(&mut Button::default(), &[100, 120], 1000).is_empty());
        assert!(presses(&mut Button::default(), &[100, 4000], 5000).is_empty());
    }

    #[test]
    fn held_since_the_start_does_not_count() {
        let mut button = Button::default();
        assert!(presses(&mut button, &[0, 500], 1000).is_empty());
        assert!(!button.step(true, Duration::from_millis(1000)));
        assert!(button.step(false, Duration::from_millis(1100)));
    }

    const NOW: Duration = Duration::from_secs(1000);

    #[test]
    fn the_button_does_nothing_in_a_call() {
        let mut sleep = Sleep::default();
        sleep.press(true, NOW);
        assert!(!sleep.is_asleep());
        sleep.press(false, NOW);
        assert!(sleep.is_asleep());
        sleep.press(false, NOW);
        assert!(!sleep.is_asleep());
        // Whatever goes on, a dark display can always be switched on.
        sleep.press(false, NOW);
        sleep.press(true, NOW);
        assert!(!sleep.is_asleep());
    }

    #[test]
    fn messages_and_calls_wake_it_unless_they_disturb() {
        for cause in [Cause::Message, Cause::IncomingCall] {
            let mut sleep = Sleep::default();
            assert!(!sleep.wake(cause, false, NOW), "it is awake");
            sleep.press(false, NOW);
            assert!(!sleep.wake(cause, true, NOW));
            assert!(sleep.is_asleep());
            assert!(sleep.wake(cause, false, NOW));
            assert!(!sleep.is_asleep());
        }
    }

    #[test]
    fn it_falls_asleep_when_nobody_uses_it() {
        let limit = Some(Duration::from_secs(300));
        let at = Duration::from_secs;
        let mut sleep = Sleep::default();
        assert!(!sleep.idle(limit, at(299)));
        // The clock starts again with a touch or a call.
        sleep.keep_awake(at(299));
        assert!(!sleep.idle(limit, at(598)));
        assert!(sleep.idle(limit, at(599)));
        assert!(sleep.is_asleep());
        assert!(!sleep.idle(limit, at(5000)), "it sleeps already");
        // Awake again, it has the whole time.
        sleep.press(false, at(5000));
        assert!(!sleep.idle(limit, at(5299)));
        assert!(sleep.idle(limit, at(5300)));
        assert!(sleep.wake(Cause::Message, false, at(9000)));
        assert!(!sleep.idle(limit, at(9299)));
        // A shorter time counts from the last use as well.
        assert!(sleep.idle(Some(at(60)), at(9299)));
    }

    #[test]
    fn never_is_never() {
        let mut sleep = Sleep::default();
        assert!(!sleep.idle(None, Duration::MAX));
    }

    #[test]
    fn a_message_right_before_the_end_can_be_read() {
        let limit = Some(Duration::from_secs(60));
        let at = Duration::from_secs;
        let mut sleep = Sleep::default();
        assert!(!sleep.wake(Cause::Message, false, at(59)));
        assert!(!sleep.idle(limit, at(118)));
        // What may not wake it does not keep it awake.
        assert!(!sleep.wake(Cause::Message, true, at(118)));
        assert!(sleep.idle(limit, at(119)));
    }

    #[test]
    fn a_touch_ends_the_sleep_and_nothing_else() {
        let ms = Duration::from_millis;
        let mut sleep = Sleep::default();
        assert!(sleep.touch(true, ms(0)), "awake since the start");
        assert!(sleep.touch(false, ms(100)));
        sleep.press(false, ms(1000));
        // It wakes, but does not press what is below it, however long it stays or moves.
        assert!(!sleep.touch(true, ms(9000)));
        assert!(!sleep.is_asleep());
        assert!(!sleep.touch(true, ms(9900)));
        assert!(!sleep.touch(false, ms(9950)));
        assert!(sleep.touch(true, ms(10_000)));
        assert!(sleep.touch(false, ms(10_100)));
    }

    #[test]
    fn nobody_presses_what_he_has_not_seen_yet() {
        let ms = Duration::from_millis;
        let mut sleep = Sleep::default();
        // A double tap.
        sleep.press(false, ms(1000));
        assert!(!sleep.touch(true, ms(9000)));
        assert!(!sleep.touch(false, ms(9060)));
        assert!(!sleep.touch(true, ms(9250)));
        assert!(!sleep.touch(false, ms(9800)));
        assert!(sleep.touch(true, ms(9900)));
        assert!(sleep.touch(false, ms(9950)));
        // A call wakes it, and the finger is already on its way.
        sleep.press(false, ms(20_000));
        assert!(sleep.wake(Cause::IncomingCall, false, ms(30_000)));
        assert!(!sleep.touch(true, ms(30_400)));
        assert!(!sleep.touch(false, ms(30_600)));
        assert!(sleep.touch(true, ms(30_700)));
    }

    #[test]
    fn a_finger_from_before_the_sleep_does_not_end_it() {
        let ms = Duration::from_millis;
        let mut sleep = Sleep::default();
        assert!(sleep.touch(true, ms(0)));
        sleep.press(false, ms(1000));
        assert!(!sleep.touch(true, ms(1100)), "it moves");
        assert!(sleep.is_asleep());
        // Nor does it press anything when the sleep is over before it is lifted.
        sleep.press(false, ms(2000));
        assert!(!sleep.touch(true, ms(5000)));
        assert!(!sleep.touch(false, ms(5100)));
        sleep.press(false, ms(6000));
        assert!(!sleep.touch(true, ms(7000)));
        assert!(!sleep.is_asleep());
    }

    #[test]
    fn a_touch_starts_the_time_again() {
        let at = Duration::from_secs;
        let mut sleep = Sleep::default();
        assert!(sleep.idle(Some(at(60)), at(60)));
        assert!(!sleep.touch(true, at(100)));
        assert!(!sleep.touch(false, at(101)));
        assert!(!sleep.idle(Some(at(60)), at(159)));
        assert!(sleep.idle(Some(at(60)), at(160)));
    }
}
