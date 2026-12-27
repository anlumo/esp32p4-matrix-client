//! Pins that are low while somebody wants something. They wake a task, also out of a nap.

use core::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use esp_idf_svc::sys::*;

use super::check;

pub struct WakePin {
    pin: gpio_num_t,
    /// Waits for it, once it runs.
    task: AtomicUsize,
}

unsafe extern "C" fn on_change(task: *mut c_void) {
    unsafe { vTaskGenericNotifyGiveFromISR(task.cast(), 0, core::ptr::null_mut()) };
}

impl WakePin {
    pub const fn new(pin: gpio_num_t) -> Self {
        Self {
            pin,
            task: AtomicUsize::new(0),
        }
    }

    /// From now on it wakes the task that calls this.
    pub fn attach(&self) -> Result<(), EspError> {
        unsafe {
            let mut config: gpio_config_t = core::mem::zeroed();
            config.pin_bit_mask = 1 << self.pin;
            config.mode = gpio_mode_t_GPIO_MODE_INPUT;
            config.pull_up_en = gpio_pullup_t_GPIO_PULLUP_ENABLE;
            config.intr_type = gpio_int_type_t_GPIO_INTR_ANYEDGE;
            check(gpio_config(&config), "pin that wakes")?;
            // Somebody else may have done this already.
            let rc = gpio_install_isr_service(0);
            if rc != ESP_ERR_INVALID_STATE {
                check(rc, "interrupts of the pins")?;
            }
            let task = xTaskGetCurrentTaskHandle();
            self.task.store(task as usize, Ordering::Relaxed);
            check(
                gpio_isr_handler_add(self.pin, Some(on_change), task.cast()),
                "interrupt of a pin",
            )
        }
    }

    pub fn is_low(&self) -> bool {
        unsafe { gpio_get_level(self.pin) == 0 }
    }

    /// For its task: until it changes, or [`Self::notify`], or for so long.
    pub fn wait(&self, longest: Option<Duration>) {
        let ticks = longest.map_or(TickType_t::MAX, |time| {
            time.as_millis() as TickType_t * configTICK_RATE_HZ / 1000
        });
        unsafe { ulTaskGenericNotifyTake(0, 1, ticks) };
    }

    /// End [`Self::wait`].
    pub fn notify(&self) {
        let task = self.task.load(Ordering::Relaxed) as TaskHandle_t;
        if !task.is_null() {
            let nothing = core::ptr::null_mut();
            unsafe { xTaskGenericNotify(task, 0, 0, eNotifyAction_eIncrement, nothing) };
        }
    }

    /// Whether it ends a nap. Only the level can do that, and meanwhile there are no
    /// interrupts for its changes.
    pub fn let_wake(&self, on: bool) {
        if self.task.load(Ordering::Relaxed) == 0 {
            return;
        }
        unsafe {
            if on {
                gpio_intr_disable(self.pin);
                gpio_wakeup_enable(self.pin, gpio_int_type_t_GPIO_INTR_LOW_LEVEL);
                return;
            }
            gpio_wakeup_disable(self.pin);
            gpio_set_intr_type(self.pin, gpio_int_type_t_GPIO_INTR_ANYEDGE);
            gpio_intr_enable(self.pin);
        }
        if self.is_low() {
            self.notify();
        }
    }
}
