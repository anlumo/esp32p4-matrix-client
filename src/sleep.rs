//! The sleep on the board: the button for it, and what is off meanwhile. When it begins
//! and ends is decided in `crates/core/src/sleep.rs`.

use core::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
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
use crate::board::{check, touch};
use crate::nap::Naps;
use crate::screen::Screen;
use crate::setup::Setup;
use crate::wifi::{Command, Wifi};

/// "BOOT", next to the USB sockets; low while it is pressed. The USB serial converter can
/// pull the pin too (schematic of the board).
const BUTTON: gpio_num_t = gpio_num_t_GPIO_NUM_35;
/// How often to look at it while it is pressed.
const LOOK: Duration = Duration::from_millis(10);

unsafe extern "C" fn on_change(task: *mut c_void) {
    unsafe { vTaskGenericNotifyGiveFromISR(task.cast(), 0, core::ptr::null_mut()) };
}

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
    unsafe {
        let mut config: gpio_config_t = core::mem::zeroed();
        config.pin_bit_mask = 1 << BUTTON;
        config.mode = gpio_mode_t_GPIO_MODE_INPUT;
        config.pull_up_en = gpio_pullup_t_GPIO_PULLUP_ENABLE;
        config.intr_type = gpio_int_type_t_GPIO_INTR_ANYEDGE;
        check(gpio_config(&config), "button pin")?;
        // Somebody else may have done this already.
        let rc = gpio_install_isr_service(0);
        if rc != ESP_ERR_INVALID_STATE {
            check(rc, "interrupts of the pins")?;
        }
        let task = xTaskGetCurrentTaskHandle();
        TASK.store(task as usize, Ordering::Relaxed);
        check(
            gpio_isr_handler_add(BUTTON, Some(on_change), task.cast()),
            "interrupt of the button",
        )?;
    }
    let start = Instant::now();
    let mut button = Button::default();
    loop {
        let down = is_pressed();
        if button.step(down, start.elapsed()) && events.send(Event::Button).is_err() {
            return Ok(());
        }
        let wait = match down {
            true => LOOK.as_millis() as TickType_t * configTICK_RATE_HZ / 1000,
            false => TickType_t::MAX,
        };
        unsafe { ulTaskGenericNotifyTake(0, 1, wait) };
    }
}

/// Somebody holds the button.
pub fn is_pressed() -> bool {
    unsafe { gpio_get_level(BUTTON) == 0 }
}

/// The task of the button, once it runs.
static TASK: AtomicUsize = AtomicUsize::new(0);

/// Whether the button ends a nap. Only the level of the pin can do that, and meanwhile there
/// are no interrupts for its changes.
pub fn let_button_wake(on: bool) {
    unsafe {
        if on {
            gpio_intr_disable(BUTTON);
            gpio_wakeup_enable(BUTTON, gpio_int_type_t_GPIO_INTR_LOW_LEVEL);
            esp_sleep_enable_gpio_wakeup();
            return;
        }
        gpio_wakeup_disable(BUTTON);
        gpio_set_intr_type(BUTTON, gpio_int_type_t_GPIO_INTR_ANYEDGE);
        gpio_intr_enable(BUTTON);
        let task = TASK.load(Ordering::Relaxed) as TaskHandle_t;
        if is_pressed() && !task.is_null() {
            xTaskGenericNotify(task, 0, 0, eNotifyAction_eIncrement, core::ptr::null_mut());
        }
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
