//! The charge of the battery in the corner of the screen.

use std::time::{Duration, Instant};

use log::{info, warn};
use p4m_core::battery::Gauge;
use p4m_ui::slint::ComponentHandle;
use p4m_ui::{App, Backlight, Battery};

use crate::board::power;

const PAUSE: Duration = Duration::from_secs(20);
/// After the sleep. Until then the voltage is still higher from the rest.
const SETTLE: Duration = Duration::from_secs(5);

pub struct Meter {
    gauge: Gauge,
    start: Instant,
    /// When to measure again.
    next: Instant,
}

impl Meter {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            gauge: Gauge::default(),
            start: now,
            next: now,
        }
    }

    /// To be called all the time.
    pub fn follow(&mut self, app: &App, asleep: bool) {
        let now = Instant::now();
        if asleep {
            self.next = now + SETTLE;
        }
        if now < self.next {
            return;
        }
        self.next = now + PAUSE;
        let percent = match power::battery() {
            Ok(mv) => {
                let brightness = app.global::<Backlight>().get_percent();
                let percent = self.gauge.measured(mv, brightness, now - self.start);
                percent.map(|percent| (percent as i32, mv))
            }
            Err(e) => {
                warn!("battery: {e}");
                None
            }
        };
        let battery = app.global::<Battery>();
        let shown = percent.map_or(-1, |(percent, _)| percent);
        if shown != battery.get_percent() {
            info!("battery: {percent:?} (percent, mV)");
            battery.set_percent(shown);
        }
    }
}
