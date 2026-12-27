//! The touch controller (GT9271, GT911 protocol), polled in its own task so that
//! drawing never costs a tap.

use p4m_core::channel::Sender;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use esp_idf_svc::sys::EspError;
use log::{info, warn};

use super::I2cDevice;
use super::display::{PANEL_H, PANEL_W};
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
    // The address depends on a pin that is not connected.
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

/// Nobody may touch the dark display. The controller itself goes on: there is no way to
/// find out without a finger whether it has woken up again.
static PAUSED: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

pub fn pause(on: bool) {
    *PAUSED.0.lock().unwrap() = on;
    PAUSED.1.notify_all();
}

/// Returns whether there was a pause.
fn wait_for_the_end_of_the_pause() -> bool {
    let mut paused = PAUSED.0.lock().unwrap();
    let was_paused = *paused;
    while *paused {
        paused = PAUSED.1.wait(paused).unwrap();
    }
    was_paused
}

fn run(touch: Gt911, events: Sender<Event>) {
    let mut touched: Option<Instant> = None;
    let mut last = None;
    let mut errors = 0_u32;
    loop {
        if wait_for_the_end_of_the_pause() {
            (touched, last) = (None, None);
            // Its last report is from the time of the pause.
            let _ = touch.clear();
        }
        let report = touch.poll().unwrap_or_else(|e| {
            errors += 1;
            if errors % 100 == 1 {
                warn!("touch: {e} (x{errors})");
            }
            None
        });
        let lost = touched.is_some_and(|t| t.elapsed() > RELEASE_AFTER);
        let event = match report {
            Some(Some(point)) => to_picture(point).map(Some),
            Some(None) if touched.is_some() => Some(None),
            None if lost => Some(None),
            _ => None,
        };
        if let Some(point) = event {
            touched = point.map(|_| Instant::now());
            // A resting finger reports the same point over and over.
            if point != last && events.send(Event::Touch(point)).is_err() {
                return;
            }
            last = point;
        }
        std::thread::sleep(POLL);
    }
}
