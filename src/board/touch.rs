//! The touch controller (GT9271, GT911 protocol), polled in its own task so that
//! drawing never costs a tap. While the display sleeps, it says itself when there is one.

use p4m_core::channel::Sender;
#[cfg(feature = "remote")]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use esp_idf_svc::sys::*;
use log::{info, warn};

use super::I2cDevice;
use super::display::{PANEL_H, PANEL_W};
use super::wake_pin::WakePin;
use crate::Event;

const PRODUCT_ID: u16 = 0x8140;
/// Status byte (bit 7: new report, low bits: number of fingers), then 8 bytes per
/// finger: track ID, x, y, size (little endian), reserved.
const REPORT: u16 = 0x814E;

const POLL: Duration = Duration::from_millis(10);
/// A touched controller reports all the time. Silence for this long means that the
/// report about the release got lost.
const RELEASE_AFTER: Duration = Duration::from_millis(150);

struct Gt911(I2cDevice);

impl Gt911 {
    fn read(&self, register: u16, out: &mut [u8]) -> Result<(), EspError> {
        self.0.write_read(&register.to_be_bytes(), out)
    }

    fn clear(&self) -> Result<(), EspError> {
        let [high, low] = REPORT.to_be_bytes();
        self.0.write(&[high, low, 0])
    }

    /// `None`: nothing new, which says nothing about the finger. `Some(None)`: the
    /// finger was lifted.
    fn poll(&self) -> Result<Option<Option<(u16, u16)>>, EspError> {
        let mut status = [0];
        self.read(REPORT, &mut status)?;
        if status[0] & 0x80 == 0 {
            return Ok(None);
        }
        let mut finger = [0; 8];
        let touched = status[0] & 0x0F > 0;
        if touched {
            self.read(REPORT + 1, &mut finger)?;
        }
        self.clear()?;
        Ok(Some(touched.then(|| {
            (
                u16::from_le_bytes([finger[1], finger[2]]),
                u16::from_le_bytes([finger[3], finger[4]]),
            )
        })))
    }
}

/// Point on the glass to point in the picture, which is turned to the left.
fn to_picture((x, y): (u16, u16)) -> Option<(u16, u16)> {
    let (w, h) = (PANEL_W as u16, PANEL_H as u16);
    (x < w && y < h).then(|| (h - 1 - y, x))
}

pub fn start(events: Sender<Event>) -> Result<(), EspError> {
    // The address depends on the level of `REPORT_PIN` when it was switched on.
    let address = [0x5D, 0x14]
        .into_iter()
        .find(|a| super::scan_i2c().contains(a))
        .unwrap_or(0x5D);
    let touch = Gt911(I2cDevice::new(address)?);
    let mut id = [0; 4];
    touch.read(PRODUCT_ID, &mut id)?;
    info!(
        "touch controller {} at 0x{address:02X}",
        String::from_utf8_lossy(&id)
    );
    // It keeps its last report over a restart of the P4.
    touch.clear()?;

    std::thread::Builder::new()
        .name("touch".into())
        .stack_size(8192)
        .spawn(move || run(touch, events))
        .expect("start the touch task");
    Ok(())
}

/// Low from a report until somebody has read it. Waveshare's own software says that it is
/// not connected, but it is (R32 in the schematic).
pub static REPORT_PIN: WakePin = WakePin::new(gpio_num_t_GPIO_NUM_33);
/// How long to rely on that pin.
const LOOK_ANYWAY: Duration = Duration::from_secs(1);

/// The display sleeps, so ask only when there is a report.
static PAUSED: AtomicBool = AtomicBool::new(false);
static TOUCHED: AtomicBool = AtomicBool::new(false);
static BUS_IN_USE: Mutex<()> = Mutex::new(());

pub fn pause(on: bool) {
    PAUSED.store(on, Ordering::Relaxed);
    REPORT_PIN.notify();
}

/// There is a finger on the glass.
pub fn is_touched() -> bool {
    TOUCHED.load(Ordering::Relaxed)
}

/// As long as this exists, there are no questions to the controller. A nap would cut one in
/// two.
pub fn keep_off_the_bus() -> MutexGuard<'static, ()> {
    BUS_IN_USE.lock().unwrap()
}

fn run(touch: Gt911, events: Sender<Event>) {
    if REPORT_PIN.attach().is_err() {
        warn!("a touch wakes the display late");
    }
    let mut touched: Option<Instant> = None;
    let mut last = None;
    let mut errors = 0_u32;
    loop {
        let bus = keep_off_the_bus();
        let report = touch.poll().unwrap_or_else(|e| {
            errors += 1;
            if errors % 100 == 1 {
                warn!("touch: {e} (x{errors})");
            }
            None
        });
        drop(bus);
        let lost = touched.is_some_and(|t| t.elapsed() > RELEASE_AFTER);
        let event = match report {
            #[cfg(feature = "remote")]
            Some(_) if pretended::is_due() => pretended::take().map(Some),
            Some(Some(point)) => to_picture(point).map(Some),
            Some(None) if touched.is_some() => Some(None),
            None if lost => Some(None),
            _ => None,
        };
        if let Some(point) = event {
            touched = point.map(|_| Instant::now());
            TOUCHED.store(touched.is_some(), Ordering::Relaxed);
            // A resting finger reports the same point over and over.
            if point != last && events.send(Event::Touch(point)).is_err() {
                return;
            }
            last = point;
        }
        if PAUSED.load(Ordering::Relaxed) && touched.is_none() {
            REPORT_PIN.wait(Some(LOOK_ANYWAY));
        } else {
            std::thread::sleep(POLL);
        }
    }
}

/// A touch without a finger, for tests: after a reset the controller has a report as well,
/// about 0.4 s later. All is real but what is in it.
#[cfg(feature = "remote")]
pub mod pretended {
    use super::*;

    const RESET: gpio_num_t = gpio_num_t_GPIO_NUM_23;
    const NONE: u32 = u32::MAX;
    static POINT: AtomicU32 = AtomicU32::new(NONE);

    pub(super) fn is_due() -> bool {
        POINT.load(Ordering::Relaxed) != NONE
    }

    pub(super) fn take() -> Option<(u16, u16)> {
        let point = POINT.swap(NONE, Ordering::Relaxed);
        (point != NONE).then_some(((point >> 16) as u16, point as u16))
    }

    pub fn touch(x: u16, y: u16) {
        let wait = |ms| std::thread::sleep(Duration::from_millis(ms));
        let pin = gpio_num_t_GPIO_NUM_33;
        let bus = keep_off_the_bus();
        unsafe {
            gpio_set_level(RESET, 0);
            gpio_set_direction(RESET, gpio_mode_t_GPIO_MODE_OUTPUT);
            // The level at the end of the reset selects the address 0x5D.
            gpio_set_level(pin, 0);
            gpio_set_direction(pin, gpio_mode_t_GPIO_MODE_OUTPUT);
            wait(10);
            gpio_set_level(RESET, 1);
            wait(60);
            gpio_set_direction(pin, gpio_mode_t_GPIO_MODE_INPUT);
        }
        POINT.store(u32::from(x) << 16 | u32::from(y), Ordering::Relaxed);
        drop(bus);
    }
}
