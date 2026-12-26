//! The camera's sensor, an OV5647 (ID 0x5647) on the shared I2C bus. It sends raw
//! Bayer pictures over two MIPI lanes. Exposure, gain and white balance are its own
//! automatics.
//!
//! What it can send (its whole area is 2592x1944): 2592x1944 at 15 pictures per second,
//! 1920x1080 at 30 (cut out of the middle), 1280x960 at 45 and 640x480 at 90 (whole
//! area, pixels put together). We use the last two at 30, without the lines above and
//! below that a 16:9 picture does not show, see [`Mode`].

use std::time::Duration;

use esp_idf_svc::sys::*;
use log::{error, info};
use p4m_core::exposure::{Exposure, STEP};

use super::I2cDevice;

const ADDRESS: u16 = 0x36;
const ID: u16 = 0x5647;

/// Both show exactly the same part of the scene, and have the same time per line, so the
/// same exposure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 640x360, for calls: 2x2 pixels put together, and of those every second one in both
    /// directions. The sensor cannot put more together.
    Small,
    /// 1280x720: 2x2 pixels put together.
    Large,
}

impl Mode {
    pub const fn width(self) -> usize {
        match self {
            Self::Small => 640,
            Self::Large => 1280,
        }
    }

    pub const fn height(self) -> usize {
        self.width() * 9 / 16
    }

    /// YUV 4:2:0
    pub const fn bytes(self) -> usize {
        self.width() * self.height() * 3 / 2
    }

    fn registers(self) -> &'static [(u16, u8)] {
        match self {
            Self::Small => SMALL,
            Self::Large => LARGE,
        }
    }
}

/// The most pictures per second. Fewer are possible, see [`Sensor::set_rate`].
pub const FPS: u32 = 30;
pub const LEAST_FPS: u32 = 5;
/// Independent of the rate.
const LINES_PER_SECOND: u32 = 1639 * FPS;
const _: () = assert!(STEP == LINES_PER_SECOND / 100);
pub const LANES: u8 = 2;
/// Megabits per second and lane.
pub const LANE_RATE: i32 = 442;

const STANDBY: u16 = 0x0100;
const RESET: u16 = 0x0103;
const CHIP_ID: u16 = 0x300A;
const MIPI: u16 = 0x4800;
/// Per picture, with those that are only time.
const LINES: u16 = 0x380E;

/// From Espressif's esp_cam_sensor 2.7.0 (1280x960, Apache-2.0), with other values for
/// what is marked.
#[rustfmt::skip]
const REGISTERS: &[(u16, u8)] = &[
    // clocks: 10 bits, two lanes
    (0x3034, 0x1A), (0x3035, 0x21), (0x3036, 0x6A), (0x303C, 0x11), (0x3106, 0xF5),
    // 2x2 pixels become one
    (0x3820, 0x01), (0x3821, 0x03), (0x3827, 0xEC), (0x370C, 0x03), (0x3612, 0x59),
    (0x3618, 0x00),
    // correction of the lens shading
    (0x5000, 0xFF), (0x583E, 0xF0), (0x583F, 0x40),
    (0x5003, 0x08), (0x5A00, 0x08), (0x3000, 0x00), (0x3001, 0x00), (0x3002, 0x00),
    (0x3016, 0x08), (0x3017, 0xE0), (0x3018, 0x44), (0x301C, 0xF8), (0x301D, 0xF0),
    // Highest gain: 62 (changed). With 0x3FF, the highest number there is, the automatics
    // jump between it and about half of it in a dim room, up to 7 times per second.
    (0x3A18, 0x03), (0x3A19, 0xE0),
    (0x3B07, 0x0C),
    // 1796 clocks per line and 1639 lines per picture (changed: 30 pictures per second,
    // which also allows 30 ms of exposure)
    (0x380C, 0x07), (0x380D, 0x04), (0x380E, 0x06), (0x380F, 0x67),
    (0x3630, 0x2E), (0x3632, 0xE2), (0x3633, 0x23), (0x3634, 0x44), (0x3636, 0x06),
    (0x3620, 0x64), (0x3621, 0xE0), (0x3600, 0x37), (0x3704, 0xA0), (0x3703, 0x5A),
    (0x3715, 0x78), (0x3717, 0x01), (0x3731, 0x02), (0x370B, 0x60), (0x3705, 0x1A),
    (0x3F05, 0x02), (0x3F06, 0x10), (0x3F01, 0x0A),
    // Lamps flicker with 100 Hz here (changed), so the exposure is a multiple of 10 ms:
    // 491 lines each, at most 3.
    (0x3C01, 0x80), (0x3C00, 0x44),
    (0x3A08, 0x01), (0x3A09, 0xEB), (0x3A0E, 0x03),
    (0x3A0A, 0x01), (0x3A0B, 0x99), (0x3A0D, 0x03),
    // wanted brightness: 0x50, 8 % more or less, and the limits for fast changes
    (0x3A0F, 0x56), (0x3A10, 0x49), (0x3A1B, 0x56), (0x3A1E, 0x49), (0x3A11, 0xAC),
    (0x3A1F, 0x24),
    (0x4001, 0x02), (0x4000, 0x09), (0x4837, 0x16),
    (0x3212, 0xA0),
];

/// Columns 32 to 2591 and lines 256 to 1695 of the area, after the pixels that the
/// correction of the picture needs around it.
#[rustfmt::skip]
const LARGE: &[(u16, u8)] = &[
    (0x3814, 0x31), (0x3815, 0x31),
    (0x3808, 0x05), (0x3809, 0x00), (0x380A, 0x02), (0x380B, 0xD0),
    (0x3800, 0x00), (0x3801, 0x18), (0x3802, 0x00), (0x3803, 0xFC),
    (0x3804, 0x0A), (0x3805, 0x27), (0x3806, 0x06), (0x3807, 0xA7),
    (0x3811, 0x04), (0x3813, 0x02),
    (0x4004, 0x04),
];

/// The same part. What belongs to the pixels that are left out is from the 640x480 of
/// Linux (drivers/media/i2c/ov5647.c).
#[rustfmt::skip]
const SMALL: &[(u16, u8)] = &[
    (0x3814, 0x35), (0x3815, 0x35), (0x3708, 0x64), (0x3709, 0x52),
    (0x3808, 0x02), (0x3809, 0x80), (0x380A, 0x01), (0x380B, 0x68),
    (0x3800, 0x00), (0x3801, 0x10), (0x3802, 0x00), (0x3803, 0xF8),
    (0x3804, 0x0A), (0x3805, 0x2F), (0x3806, 0x06), (0x3807, 0xA7),
    (0x3811, 0x04), (0x3813, 0x02),
    (0x4004, 0x02),
];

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

    /// Send pictures. The receiver has to be ready.
    pub fn start(&self, mode: Mode, fps: u32) -> Result<(), EspError> {
        self.write(STANDBY, 0)?;
        self.write(RESET, 1)?;
        std::thread::sleep(Duration::from_millis(10));
        let registers = REGISTERS.iter().chain(mode.registers());
        for &(register, value) in registers {
            self.write(register, value)?;
        }
        self.set_rate(fps)?;
        // The clock lane rests between the lines.
        self.write(MIPI, 0x24)?;
        self.write(STANDBY, 1)
    }

    /// With fewer pictures the sensor waits longer after each. That costs nothing: neither
    /// receiver nor memory have to do with the pictures that are left out. The lines keep
    /// their time, and so does the exposure.
    pub fn set_rate(&self, fps: u32) -> Result<(), EspError> {
        let lines = LINES_PER_SECOND / fps.clamp(LEAST_FPS, FPS);
        self.write(LINES, (lines >> 8) as u8)?;
        self.write(LINES + 1, lines as u8)
    }

    /// Coloured bars instead of the scene, for tests that need not see the room.
    #[cfg(feature = "remote")]
    pub fn show_bars(&self) -> Result<(), EspError> {
        self.write(0x503D, 0x80)
    }

    /// No pictures any more; the sensor sleeps.
    pub fn stop(&self) -> Result<(), EspError> {
        self.write(MIPI, 0x25)?;
        self.write(STANDBY, 0)
    }

    /// What the automatics chose, or the last [`Sensor::expose`].
    pub fn exposure(&self) -> Result<Exposure, EspError> {
        let get = |register| self.read(register).map(u32::from);
        Ok(Exposure {
            lines: (get(0x3500)? << 16 | get(0x3501)? << 8 | get(0x3502)?) >> 4,
            gain: get(0x350A)? << 8 | get(0x350B)?,
        })
    }

    /// From now on this instead of the automatics. The picture after the next one is the
    /// first that has it.
    pub fn expose(&self, exposure: Exposure) -> Result<(), EspError> {
        let Exposure { lines, gain } = exposure;
        self.write(0x3503, 0x03)?;
        for (register, value) in [
            (0x3500, lines >> 12),
            (0x3501, lines >> 4 & 0xFF),
            (0x3502, lines << 4 & 0xFF),
            (0x350A, gain >> 8),
            (0x350B, gain & 0xFF),
        ] {
            self.write(register, value as u8)?;
        }
        Ok(())
    }

    /// For the log.
    pub fn state(&self) -> Result<String, EspError> {
        let Exposure { lines, gain } = self.exposure()?;
        Ok(format!(
            "exposure {lines} lines, gain {:.1}",
            gain as f32 / 16.0
        ))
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
