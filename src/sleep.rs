//! The sleep on the board: the button for it, and what is off meanwhile. When it begins
//! and ends is decided in `crates/core/src/sleep.rs`.

use std::time::{Duration, Instant};

use esp_idf_svc::sys::*;
use log::{error, info};
use p4m_core::channel::Sender;
use p4m_core::sleep::Button;
use p4m_ui::slint::ComponentHandle;
use p4m_ui::{Backlight, Wifi as WifiPage, WifiStep};

use crate::Event;
use crate::board::audio::Silence;
use crate::board::clock::{FULL, SLOW, set_clock};
use crate::board::display::set_backlight;
use crate::board::touch;
use crate::board::wake_pin::WakePin;
use crate::nap::Naps;
use crate::screen::Screen;
use crate::setup::Setup;
use crate::wifi::{Command, Wifi};

/// "BOOT", next to the USB sockets; low while it is pressed. The USB serial converter can
/// pull the pin too (schematic of the board).
pub static BUTTON: WakePin = WakePin::new(gpio_num_t_GPIO_NUM_35);
/// How often to look at it while it is pressed.
const LOOK: Duration = Duration::from_millis(10);

/// Report short presses with [`Event::Button`].
pub fn start_button(events: Sender<Event>) {
    let thread = std::thread::Builder::new().name("button".into());
    let started = thread.stack_size(6 * 1024).spawn(move || {
        if let Err(e) = watch(&events) {
            error!("no button: {e}");
        }
    });
    if let Err(e) = started {
        error!("no task for the button: {e}");
    }
}

fn watch(events: &Sender<Event>) -> Result<(), EspError> {
    BUTTON.attach()?;
    let start = Instant::now();
    let mut button = Button::default();
    loop {
        let down = BUTTON.is_low();
        if button.step(down, start.elapsed()) && events.send(Event::Button).is_err() {
            return Ok(());
        }
        BUTTON.wait(down.then_some(LOOK));
    }
}

/// Switches the parts of the board off and on.
pub struct Sleeper {
    asleep: bool,
    wifi: Wifi,
    silence: Option<Silence>,
    naps: Naps,
}

impl Sleeper {
    pub fn new(wifi: Wifi) -> Self {
        Self {
            asleep: false,
            wifi,
            silence: None,
            naps: Naps::new(),
        }
    }

    /// Do what was decided. Returns whether it sleeps now. `since` is when the reason
    /// for a change came.
    pub fn follow(&mut self, screen: &mut Screen, setup: &Setup, since: Instant) -> bool {
        let asleep = setup.ui.is_asleep();
        if asleep != self.asleep {
            self.asleep = asleep;
            if asleep {
                self.fall_asleep(screen);
                info!("asleep after {:?}", since.elapsed());
            } else {
                self.wake_up(screen);
                info!("awake, first picture after {:?}", since.elapsed());
            }
        }
        asleep
    }

    /// While it sleeps, instead of drawing. Returns how long the main loop may wait.
    pub fn rest(&mut self, screen: &Screen) -> Duration {
        screen.rest().min(self.naps.rest())
    }

    fn fall_asleep(&mut self, screen: &mut Screen) {
        // A finger on the glass would be there forever.
        screen.touch(None);
        let page = screen.app.global::<WifiPage>();
        if page.get_step() == WifiStep::Code {
            // The camera goes off with it. It must not be on while the display is dark.
            page.set_step(WifiStep::List);
        }
        touch::pause(true);
        set_backlight(0);
        screen.display.sleep();
        self.silence = Silence::begin();
        self.wifi.send(Command::SavePower(true));
        set_clock(SLOW);
        self.naps = Naps::new();
    }

    fn wake_up(&mut self, screen: &mut Screen) {
        set_clock(FULL);
        self.wifi.send(Command::SavePower(false));
        let start = Instant::now();
        if let Err(e) = screen.display.wake() {
            // Login and unsent texts are in the flash, and a dark display is of no use.
            error!("the display does not wake up: {e}");
            unsafe { esp_restart() };
        }
        let panel = start.elapsed();
        self.silence = None;
        let audio = start.elapsed();
        screen.redraw();
        let drawn = start.elapsed();
        screen.display.switch_on();
        info!("panel {panel:?}, audio {audio:?}, drawn {drawn:?}");
        set_backlight(screen.app.global::<Backlight>().get_percent() as u32);
        touch::pause(false);
    }
}
