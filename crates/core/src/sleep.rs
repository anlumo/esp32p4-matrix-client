//! Sleeping: the display is dark until somebody writes or calls, or the button is
//! pressed again. It begins with the button, or when nobody has used the display for
//! some minutes.

use std::time::Duration;

use crate::quiet::{allowed, Cause};

/// Contacts bounce, and a PC that opens the serial port can pull the pin for a moment.
const SHORTEST: Duration = Duration::from_millis(30);
/// A PC can hold the pin as long as its port is open.
const LONGEST: Duration = Duration::from_secs(2);
/// The contacts also bounce at the end.
const PAUSE: Duration = Duration::from_millis(150);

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
}

impl Sleep {
    pub fn is_asleep(self) -> bool {
        self.asleep
    }

    /// `call`: there is a call on the screen, or it rings.
    pub fn press(&mut self, call: bool, now: Duration) {
        self.asleep = !self.asleep && !call;
        self.used = now;
    }

    /// Somebody touches the display, or there is a call.
    pub fn keep_awake(&mut self, now: Duration) {
        self.used = now;
    }

    /// True if it falls asleep, because nobody has used it for so long. `None` is never.
    pub fn idle(&mut self, limit: Option<Duration>, now: Duration) -> bool {
        let is_over = limit.is_some_and(|limit| now.saturating_sub(self.used) >= limit);
        let tired = !self.asleep && is_over;
        self.asleep |= tired;
        tired
    }

    /// Something happened. True if that ends the sleep. If it is awake, it stays so for the
    /// whole time again: a message right before the end would be overlooked in the dark.
    pub fn wake(&mut self, cause: Cause, do_not_disturb: bool, now: Duration) -> bool {
        if !allowed(cause, do_not_disturb).wake {
            return false;
        }
        self.used = now;
        core::mem::take(&mut self.asleep)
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
}
