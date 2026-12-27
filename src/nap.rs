//! Naps while the display sleeps: both cores stand still for some seconds, then look for
//! packets. The ESP32-C6 stays in the WiFi and keeps them until then; it cannot wake this
//! chip.

use std::ffi::CStr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use esp_idf_svc::sys::*;
use log::{info, warn};

use crate::board::touch;
use crate::{sleep, wifi};

const NAP: Duration = Duration::from_secs(2);
/// It has to be quiet for this long before a nap.
const QUIET: Duration = Duration::from_millis(150);
/// So many times as long after there was something to do. It often takes several questions
/// to the server to get a message, and each would wait for the end of a nap.
const AFTER_WORK: u32 = 5;
/// The same after a packet. More can follow, and with power saving each needs up to 300 ms. A
/// nap in between can look to the server as if they were lost, and then it sends more slowly.
const AFTER_PACKET: u32 = 3;
/// Reads what the ESP32-C6 has received.
const READER: &CStr = c"sdio_read";
/// Per cent of the time that both cores have nothing to do when it is quiet.
const IDLE: u32 = 90;
/// Naps between two lines in the log, three quarters of an hour or so.
const LOG: u32 = 1000;

/// Somebody waits for an answer that comes soon.
static WAITING: AtomicU32 = AtomicU32::new(0);

/// There are no naps as long as this exists.
pub struct Awake(());

impl Awake {
    pub fn new() -> Self {
        WAITING.fetch_add(1, Ordering::Relaxed);
        Self(())
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        WAITING.fetch_sub(1, Ordering::Relaxed);
    }
}

pub struct Naps {
    /// So many times [`QUIET`] are missing.
    missing: u32,
    since: Instant,
    idle: [u32; 2],
    reader: TaskHandle_t,
    /// How long it has worked so far.
    read: u32,
    count: u32,
}

impl Naps {
    pub fn new() -> Self {
        Self {
            missing: AFTER_WORK,
            since: Instant::now(),
            idle: idle(),
            reader: unsafe { xTaskGetHandle(READER.as_ptr()) },
            read: 0,
            count: 0,
        }
    }

    /// Take a nap if nobody has anything to do. Returns how long to wait for the next try.
    pub fn rest(&mut self) -> Duration {
        // Joining a network has its own time limits.
        if !wifi::is_connected() {
            self.missing = AFTER_WORK;
            return Duration::MAX;
        }
        let time = self.since.elapsed();
        if time >= QUIET {
            let now = idle();
            let least = time.as_micros() as u32 / 100 * IDLE;
            let busy = (0..2).any(|core| now[core].wrapping_sub(self.idle[core]) < least);
            let waiting = WAITING.load(Ordering::Relaxed) > 0;
            let read = self.read();
            self.missing = if busy || waiting {
                AFTER_WORK
            } else if read != self.read {
                AFTER_PACKET
            } else {
                self.missing.saturating_sub(1)
            };
            self.read = read;
            let held = sleep::BUTTON.is_low() || touch::is_touched();
            if self.missing == 0 && !wifi_chip_is_busy() && !held {
                self.nap();
                self.missing = 1;
            }
            (self.since, self.idle) = (Instant::now(), idle());
        }
        QUIET
    }

    fn read(&self) -> u32 {
        let mut task = TaskStatus_t::default();
        if !self.reader.is_null() {
            // Neither its stack nor its state is of interest; that would take long.
            unsafe { vTaskGetInfo(self.reader, &mut task, 0, eTaskState_eRunning) };
        }
        task.ulRunTimeCounter
    }

    fn nap(&mut self) {
        let start = Instant::now();
        let pins = [&sleep::BUTTON, &touch::REPORT_PIN];
        let bus = touch::keep_off_the_bus();
        pins.iter().for_each(|pin| pin.let_wake(true));
        let rc = unsafe {
            esp_sleep_enable_gpio_wakeup();
            esp_sleep_enable_timer_wakeup(NAP.as_micros() as u64);
            esp_light_sleep_start()
        };
        let slept = start.elapsed();
        // First, or a short press would be over already.
        pins.iter().for_each(|pin| pin.let_wake(false));
        drop(bus);
        catch_up(slept);
        if rc != ESP_OK {
            warn!("no nap: {rc}");
        } else if slept < NAP * 9 / 10 {
            info!("nap {} ended early: {slept:?}", self.count);
        } else if self.count % LOG == 0 {
            info!("nap {}: {slept:?}", self.count);
        }
        self.count += 1;
    }
}

/// Microseconds in which the cores had nothing to do.
fn idle() -> [u32; 2] {
    [0, 1].map(|core| unsafe { ulTaskGetIdleRunTimeCounterForCore(core) })
}

/// Something is on the wires to the ESP32-C6, or it has something for us. A nap would cut it
/// in two.
fn wifi_chip_is_busy() -> bool {
    /// SDMMC, which is not in the bindings.
    const BASE: usize = 0x5008_3000;
    const RINTSTS: usize = 0x44;
    const STATUS: usize = 0x48;
    /// Interrupt of slot 1.
    const NEWS: u32 = 1 << 17;
    /// State of the command, and whether the data lines are in use.
    const TRANSFER: u32 = 0xF << 4 | 0b11 << 9;
    // SAFETY: the registers can be read at any time once the WiFi has started.
    let read = |register| unsafe { ((BASE + register) as *const u32).read_volatile() };
    read(RINTSTS) & NEWS != 0 || read(STATUS) & TRANSFER != 0
}

/// The clock of the scheduler has stood still. In small steps, because whoever waits
/// already would see its time run out: 1 s for an answer of the ESP32-C6.
fn catch_up(slept: Duration) {
    const STEP: TickType_t = 100;
    let mut ticks = slept.as_millis() as TickType_t * configTICK_RATE_HZ / 1000;
    while ticks > 0 {
        let step = ticks.min(STEP);
        ticks -= step;
        unsafe {
            xTaskCatchUpTicks(step);
            vTaskDelay(1);
        }
    }
}
