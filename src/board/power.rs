//! What the board can say about its power: the voltage at the connector for the battery and,
//! for tests, the temperature of the chip. It cannot measure a current, and the charger's
//! signal does not lead to the processor.

use std::sync::Mutex;

use esp_idf_svc::sys::*;

use super::check;

/// GPIO20 gets a third of the voltage (R92 and R93 of the schematic).
const BATTERY: adc_channel_t = adc_channel_t_ADC_CHANNEL_4;
const DIVIDER: i32 = 3;
const RANGE: adc_atten_t = adc_atten_t_ADC_ATTEN_DB_12;

/// In mV. Without a battery it is what the charger puts out.
pub fn battery() -> Result<i32, EspError> {
    const COUNT: i32 = 32;
    // The ADC can only be taken once.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap();
    let mut unit = core::ptr::null_mut();
    let mut table = core::ptr::null_mut();
    let mut sum = 0;
    unsafe {
        let config = adc_oneshot_unit_init_cfg_t::default();
        check(adc_oneshot_new_unit(&config, &mut unit), "ADC")?;
        let config = adc_oneshot_chan_cfg_t {
            atten: RANGE,
            bitwidth: adc_bitwidth_t_ADC_BITWIDTH_DEFAULT,
        };
        let mut result = check(
            adc_oneshot_config_channel(unit, BATTERY, &config),
            "ADC channel",
        );
        let config = adc_cali_curve_fitting_config_t {
            chan: BATTERY,
            atten: RANGE,
            ..Default::default()
        };
        result = result.and(check(
            adc_cali_create_scheme_curve_fitting(&config, &mut table),
            "calibration of the ADC",
        ));
        for _ in 0..COUNT {
            let (mut raw, mut voltage) = (0, 0);
            result = result
                .and_then(|_| check(adc_oneshot_read(unit, BATTERY, &mut raw), "ADC value"))
                .and_then(|_| check(adc_cali_raw_to_voltage(table, raw, &mut voltage), "voltage"));
            sum += voltage;
        }
        if !table.is_null() {
            let _ = check(adc_cali_delete_scheme_curve_fitting(table), "ADC");
        }
        let _ = check(adc_oneshot_del_unit(unit), "ADC");
        result?;
    }
    Ok(sum * DIVIDER / COUNT)
}

/// In degrees Celsius.
#[cfg(feature = "remote")]
pub fn temperature() -> Result<f32, EspError> {
    let mut sensor = core::ptr::null_mut();
    let mut value = 0.0;
    unsafe {
        let config = temperature_sensor_config_t {
            range_min: 20,
            range_max: 100,
            ..Default::default()
        };
        check(
            temperature_sensor_install(&config, &mut sensor),
            "temperature sensor",
        )?;
        let result = check(temperature_sensor_enable(sensor), "temperature sensor");
        std::thread::sleep(std::time::Duration::from_millis(10));
        let result = result.and_then(|_| {
            check(
                temperature_sensor_get_celsius(sensor, &mut value),
                "temperature",
            )
        });
        let _ = temperature_sensor_disable(sensor);
        let _ = temperature_sensor_uninstall(sensor);
        result?;
    }
    Ok(value)
}
