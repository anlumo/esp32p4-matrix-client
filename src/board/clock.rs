//! The clock of both cores. Peripherals have clocks of their own, and that of their
//! registers is the same for both speeds here (rtc_clk.c of ESP-IDF).

use esp_idf_svc::hal::interrupt;
use esp_idf_svc::sys::*;
use log::error;

/// As `CONFIG_ESP_DEFAULT_CPU_FREQ_MHZ`.
pub const FULL: u32 = 400;
/// The slowest speed that keeps the clock of the registers.
pub const SLOW: u32 = 100;

// Of ESP-IDF, but not in its bindings. The PSRAM must not be faster than the bus to it,
// which gets its clock from the cores.
unsafe extern "C" {
    fn esp_clk_utils_mspi_speed_mode_sync_before_cpu_freq_switching(source: u32, mhz: u32);
    fn esp_clk_utils_mspi_speed_mode_sync_after_cpu_freq_switching(source: u32, mhz: u32);
}

/// ESP-IDF's power management does the same, but it would cost time in each interrupt and
/// each wait during calls.
pub fn set_clock(mhz: u32) {
    let mut config = rtc_cpu_freq_config_t::default();
    if !unsafe { rtc_clk_cpu_freq_mhz_to_config(mhz, &mut config) } {
        return error!("{mhz} MHz is not possible");
    }
    interrupt::free(|| unsafe {
        esp_clk_utils_mspi_speed_mode_sync_before_cpu_freq_switching(config.source_freq_mhz, mhz);
        rtc_clk_cpu_freq_set_config_fast(&config);
        esp_clk_utils_mspi_speed_mode_sync_after_cpu_freq_switching(config.source_freq_mhz, mhz);
    });
}

#[cfg(feature = "remote")]
pub fn clock() -> u32 {
    let mut config = rtc_cpu_freq_config_t::default();
    unsafe { rtc_clk_cpu_freq_get_config(&mut config) };
    config.freq_mhz
}
