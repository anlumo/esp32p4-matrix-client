//! What is on the board: panel, touch, and the I2C bus that touch, audio codecs
//! and camera share.

// Some of it is only for the test aid (src/remote.rs).
macro_rules! camera_modules {
    ($($name:ident),*) => {
        $(#[cfg_attr(not(feature = "remote"), allow(dead_code))]
        pub mod $name;)*
    };
}

pub mod audio;
camera_modules!(camera, h264, memory, ov5647, player, ppa, video);
pub mod clock;
pub mod display;
pub mod gcm;
#[cfg(feature = "remote")]
pub mod load;
#[rustfmt::skip]
mod panel_init;
#[cfg(feature = "remote")]
pub mod power;
pub mod touch;
pub mod wake_pin;

use std::sync::OnceLock;

use esp_idf_svc::sys::*;
use log::error;

/// ESP-IDF error code to `Result`, with a log line.
pub fn check(rc: esp_err_t, what: &str) -> Result<(), EspError> {
    EspError::convert(rc).inspect_err(|e| error!("{what}: {e}"))
}

struct Bus(i2c_master_bus_handle_t);
// SAFETY: the driver locks the bus for every transfer.
unsafe impl Send for Bus {}
unsafe impl Sync for Bus {}

static BUS: OnceLock<Bus> = OnceLock::new();

/// The board's I2C bus (SDA 7, SCL 8), set up on first use.
pub fn i2c_bus() -> Result<i2c_master_bus_handle_t, EspError> {
    if let Some(bus) = BUS.get() {
        return Ok(bus.0);
    }
    let mut bus = core::ptr::null_mut();
    unsafe {
        let mut config: i2c_master_bus_config_t = core::mem::zeroed();
        config.i2c_port = 1;
        config.sda_io_num = gpio_num_t_GPIO_NUM_7;
        config.scl_io_num = gpio_num_t_GPIO_NUM_8;
        config.__bindgen_anon_1.clk_source = soc_periph_i2c_clk_src_t_I2C_CLK_SRC_DEFAULT;
        config.glitch_ignore_cnt = 7;
        config.flags.set_enable_internal_pullup(1);
        check(i2c_new_master_bus(&config, &mut bus), "I2C bus")?;
    }
    Ok(BUS.get_or_init(|| Bus(bus)).0)
}

/// One device on the bus.
pub struct I2cDevice(i2c_master_dev_handle_t);
// SAFETY: see `Bus`.
unsafe impl Send for I2cDevice {}

const TIMEOUT_MS: i32 = 100;

impl I2cDevice {
    pub fn new(address: u16) -> Result<Self, EspError> {
        let mut device = core::ptr::null_mut();
        unsafe {
            let mut config: i2c_device_config_t = core::mem::zeroed();
            config.dev_addr_length = i2c_addr_bit_len_t_I2C_ADDR_BIT_LEN_7;
            config.device_address = address;
            config.scl_speed_hz = 400_000;
            check(
                i2c_master_bus_add_device(i2c_bus()?, &config, &mut device),
                "I2C device",
            )?;
        }
        Ok(Self(device))
    }

    pub fn write(&self, data: &[u8]) -> Result<(), EspError> {
        EspError::convert(unsafe {
            i2c_master_transmit(self.0, data.as_ptr(), data.len(), TIMEOUT_MS)
        })
    }

    pub fn write_read(&self, data: &[u8], out: &mut [u8]) -> Result<(), EspError> {
        EspError::convert(unsafe {
            i2c_master_transmit_receive(
                self.0,
                data.as_ptr(),
                data.len(),
                out.as_mut_ptr(),
                out.len(),
                TIMEOUT_MS,
            )
        })
    }
}

impl Drop for I2cDevice {
    fn drop(&mut self) {
        let _ = check(unsafe { i2c_master_bus_rm_device(self.0) }, "I2C device");
    }
}

/// Addresses that answer on the bus, to see which parts are there.
pub fn scan_i2c() -> Vec<u16> {
    let Ok(bus) = i2c_bus() else {
        return Vec::new();
    };
    (0x08..0x78)
        .filter(|&address| unsafe { i2c_master_probe(bus, address, 20) } == ESP_OK)
        .collect()
}
