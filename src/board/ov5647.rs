//! The camera's sensor, an OV5647 (ID 0x5647) on the shared I2C bus. It sends raw
//! Bayer pictures over two MIPI lanes.
//!
//! What it can send (its whole area is 2592x1944): 2592x1944 at 15 pictures per second,
//! 1920x1080 at 30 (cut out of the middle), 1280x960 at 45 and 640x480 at 90 (whole
//! area, pixels put together).

use esp_idf_svc::sys::*;
use log::{error, info};

use super::I2cDevice;

const ADDRESS: u16 = 0x36;
const ID: u16 = 0x5647;

const STANDBY: u16 = 0x0100;
const CHIP_ID: u16 = 0x300A;
const MIPI: u16 = 0x4800;

pub struct Sensor(I2cDevice);

impl Sensor {
    /// Fails if there is no OV5647.
    pub fn find() -> Result<Self, EspError> {
        let sensor = Self(I2cDevice::new(ADDRESS)?);
        let id = u16::from_be_bytes([sensor.read(CHIP_ID)?, sensor.read(CHIP_ID + 1)?]);
        if id != ID {
            error!("camera: unknown sensor {id:04X}");
            return Err(EspError::from_infallible::<ESP_ERR_NOT_FOUND>());
        }
        Ok(sensor)
    }

    fn read(&self, register: u16) -> Result<u8, EspError> {
        let mut value = [0];
        self.0.write_read(&register.to_be_bytes(), &mut value)?;
        Ok(value[0])
    }

    fn write(&self, register: u16, value: u8) -> Result<(), EspError> {
        let [high, low] = register.to_be_bytes();
        self.0.write(&[high, low, value])
    }

    /// No pictures any more; the sensor sleeps.
    pub fn stop(&self) -> Result<(), EspError> {
        self.write(MIPI, 0x25)?;
        self.write(STANDBY, 0)
    }
}

/// The sensor has no reset line, so it would go on after a restart in the middle of a
/// recording.
pub fn switch_off() {
    match Sensor::find().and_then(|sensor| sensor.stop()) {
        Ok(()) => info!("camera: OV{ID:04X} at 0x{ADDRESS:02X}, off"),
        Err(e) => error!("no camera: {e}"),
    }
}
