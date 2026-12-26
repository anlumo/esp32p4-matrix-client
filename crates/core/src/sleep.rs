//! Sleeping: the display is dark until somebody writes or calls, or the button is
//! pressed again.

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
}

impl Sleep {
    pub fn is_asleep(self) -> bool {
        self.asleep
    }

    /// `call`: there is a call on the screen, or it rings.
    pub fn press(&mut self, call: bool) {
        self.asleep = !self.asleep && !call;
    }

    /// Something happened. True if that ends the sleep.
    pub fn wake(&mut self, cause: Cause, do_not_disturb: bool) -> bool {
        let wakes = self.asleep && allowed(cause, do_not_disturb).wake;
        self.asleep &= !wakes;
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

    #[test]
    fn the_button_does_nothing_in_a_call() {
        let mut sleep = Sleep::default();
        sleep.press(true);
        assert!(!sleep.is_asleep());
        sleep.press(false);
        assert!(sleep.is_asleep());
        sleep.press(false);
        assert!(!sleep.is_asleep());
        // Whatever goes on, a dark display can always be switched on.
        sleep.press(false);
        sleep.press(true);
        assert!(!sleep.is_asleep());
    }

    #[test]
    fn messages_and_calls_wake_it_unless_they_disturb() {
        for cause in [Cause::Message, Cause::IncomingCall] {
            let mut sleep = Sleep::default();
            assert!(!sleep.wake(cause, false), "it is awake");
            sleep.press(false);
            assert!(!sleep.wake(cause, true));
            assert!(sleep.is_asleep());
            assert!(sleep.wake(cause, false));
            assert!(!sleep.is_asleep());
        }
    }
}
