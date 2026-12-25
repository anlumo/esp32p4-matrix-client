//! The 7" panel: ILI9881C over MIPI-DSI, 720x1280, used in landscape.
//!
//! There are two framebuffers in PSRAM. Slint draws into the one that is not on
//! the glass, already turned to the panel's orientation; `show` then makes the
//! driver scan out that one from the next refresh on. Nothing is copied and no
//! half-drawn picture is visible.

use core::ffi::c_void;
use core::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use esp_idf_svc::sys::*;
use log::{info, warn};

use super::check;
use super::memory::write_back;
use super::panel_init::ILI9881C_INIT;
use super::ppa::{Picture, Ppa, Shared};

/// Size of the glass; the picture is turned by 90 degrees.
pub const PANEL_W: usize = 720;
pub const PANEL_H: usize = 1280;

const RESET: gpio_num_t = gpio_num_t_GPIO_NUM_27;
const BACKLIGHT: gpio_num_t = gpio_num_t_GPIO_NUM_26;
const LEDC_TIMER: ledc_timer_t = ledc_timer_t_LEDC_TIMER_1;
const LEDC_CHANNEL: ledc_channel_t = ledc_channel_t_LEDC_CHANNEL_1;

/// Refreshes of the glass since the start.
static REFRESHES: AtomicU32 = AtomicU32::new(0);

#[unsafe(link_section = ".iram1.p4m_refresh_done")]
unsafe extern "C" fn refresh_done(
    _: esp_lcd_panel_handle_t,
    _: *mut esp_lcd_dpi_panel_event_data_t,
    _: *mut c_void,
) -> bool {
    REFRESHES.fetch_add(1, Ordering::Relaxed);
    false
}

pub struct Display {
    panel: esp_lcd_panel_handle_t,
    buffers: [*mut u16; 2],
    /// The buffer that is not on the glass.
    back: usize,
    /// Value of `REFRESHES` when the buffers were swapped. The old one is read
    /// until the count goes up.
    swapped_at: Option<u32>,
}

fn sleep_ms(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

impl Display {
    pub fn new() -> Result<Self, EspError> {
        backlight_setup()?;
        unsafe {
            // The DSI PHY is supplied by the chip's own regulator.
            let mut ldo = core::ptr::null_mut();
            let mut config: esp_ldo_channel_config_t = core::mem::zeroed();
            config.chan_id = 3;
            config.voltage_mv = 2500;
            check(esp_ldo_acquire_channel(&config, &mut ldo), "DSI PHY supply")?;

            let mut bus = core::ptr::null_mut();
            let mut config: esp_lcd_dsi_bus_config_t = core::mem::zeroed();
            config.num_data_lanes = 2;
            // Needed on chip revisions from v3.0 on.
            config.phy_clk_src =
                soc_periph_mipi_dsi_phy_pllref_clk_src_t_MIPI_DSI_PHY_PLLREF_CLK_SRC_XTAL;
            config.lane_bit_rate_mbps = 1000.0;
            check(esp_lcd_new_dsi_bus(&config, &mut bus), "DSI bus")?;

            let mut io = core::ptr::null_mut();
            let mut config: esp_lcd_dbi_io_config_t = core::mem::zeroed();
            config.lcd_cmd_bits = 8;
            config.lcd_param_bits = 8;
            check(
                esp_lcd_new_panel_io_dbi(bus, &config, &mut io),
                "DSI commands",
            )?;
            let io = PanelIo(io);

            let mut panel = core::ptr::null_mut();
            let mut config: esp_lcd_dpi_panel_config_t = core::mem::zeroed();
            config.dpi_clk_src = soc_periph_mipi_dsi_dpi_clk_src_t_MIPI_DSI_DPI_CLK_SRC_DEFAULT;
            config.dpi_clock_freq_mhz = 80.0;
            config.in_color_format = lcd_color_format_t_LCD_COLOR_FMT_RGB565;
            config.out_color_format = lcd_color_format_t_LCD_COLOR_FMT_RGB565;
            config.num_fbs = 2;
            config.video_timing = esp_lcd_video_timing_t {
                h_size: PANEL_W as u32,
                v_size: PANEL_H as u32,
                hsync_pulse_width: 50,
                hsync_back_porch: 239,
                hsync_front_porch: 33,
                vsync_pulse_width: 30,
                vsync_back_porch: 20,
                vsync_front_porch: 2,
            };
            check(esp_lcd_new_panel_dpi(bus, &config, &mut panel), "DPI panel")?;

            let mut config: gpio_config_t = core::mem::zeroed();
            config.pin_bit_mask = 1 << RESET;
            config.mode = gpio_mode_t_GPIO_MODE_OUTPUT;
            check(gpio_config(&config), "panel reset pin")?;
            for (level, ms) in [(1, 5), (0, 10), (1, 120)] {
                gpio_set_level(RESET, level);
                sleep_ms(ms);
            }
            io.init()?;

            let mut buffers = [core::ptr::null_mut::<c_void>(); 2];
            let [first, second] = &mut buffers;
            check(
                esp_lcd_dpi_panel_get_frame_buffer(
                    panel,
                    2,
                    first as *mut _,
                    second as *mut *mut c_void,
                ),
                "framebuffers",
            )?;
            let callbacks = esp_lcd_dpi_panel_event_callbacks_t {
                on_color_trans_done: None,
                on_refresh_done: Some(refresh_done),
            };
            check(
                esp_lcd_dpi_panel_register_event_callbacks(
                    panel,
                    &callbacks,
                    core::ptr::null_mut(),
                ),
                "refresh callback",
            )?;
            check(esp_lcd_panel_init(panel), "start of the video")?;
            io.send(0x29, &[])?; // display on
            info!("display ready, {PANEL_W}x{PANEL_H}, two framebuffers");
            Ok(Self {
                panel,
                buffers: buffers.map(|b| b.cast()),
                back: 1,
                swapped_at: None,
            })
        }
    }

    /// The buffer to draw the next picture into, once the glass is done with it.
    pub fn back_buffer(&mut self) -> &mut [u16] {
        if let Some(at) = self.swapped_at.take() {
            let mut waited = 0;
            while REFRESHES.load(Ordering::Relaxed) == at {
                sleep_ms(1);
                waited += 1;
                if waited == 100 {
                    warn!("the display does not refresh");
                    break;
                }
            }
        }
        // SAFETY: the driver allocated a whole picture, and it is not on the glass.
        unsafe { core::slice::from_raw_parts_mut(self.buffers[self.back], PANEL_W * PANEL_H) }
    }

    /// Copy a picture into the back buffer. Returns the panel lines it covers.
    pub fn paint(&mut self, picture: &Picture) -> Range<usize> {
        let lines = picture.y.min(PANEL_H)..(picture.y + picture.h).min(PANEL_H);
        let columns = picture.x.min(PANEL_W)..(picture.x + picture.w).min(PANEL_W);
        let buffer = self.back_buffer();
        for (line, row) in lines.clone().zip(picture.rows()) {
            buffer[line * PANEL_W..][columns.clone()].copy_from_slice(&row[..columns.len()]);
        }
        lines
    }

    /// Let the PPA draw a picture into the back buffer. `changed` are the panel lines
    /// that were drawn since the last [`Display::show`]. Those of the picture do not count,
    /// because they are not in the cache.
    pub fn paint_shared(&mut self, ppa: &Ppa, picture: &Shared, changed: &Range<usize>) {
        let buffer = self.back_buffer();
        if !changed.is_empty() {
            // 32 lines are whole cache lines.
            let end = changed.end.next_multiple_of(32).min(PANEL_H);
            let drawn = &buffer[changed.start / 32 * 32 * PANEL_W..end * PANEL_W];
            // SAFETY: the same memory as bytes.
            write_back(unsafe {
                core::slice::from_raw_parts(drawn.as_ptr().cast(), size_of_val(drawn))
            });
        }
        // An error is in the log.
        let _ = ppa.show(picture, buffer);
    }

    /// Put the back buffer on the glass. Only its panel lines `lines` were
    /// changed and have to be written back from the cache.
    pub fn show(&mut self, lines: Range<usize>) {
        let rc = unsafe {
            esp_lcd_panel_draw_bitmap(
                self.panel,
                0,
                lines.start as i32,
                PANEL_W as i32,
                lines.end as i32,
                self.buffers[self.back].cast(),
            )
        };
        let _ = check(rc, "swap of the framebuffers");
        self.swapped_at = Some(REFRESHES.load(Ordering::Relaxed));
        self.back ^= 1;
    }

    /// The picture on the glass.
    #[cfg(feature = "remote")]
    pub fn front_buffer(&self) -> &[u16] {
        unsafe { core::slice::from_raw_parts(self.buffers[self.back ^ 1], PANEL_W * PANEL_H) }
    }
}

/// Needs [`Display::new`] first.
pub fn set_backlight(percent: u32) {
    unsafe {
        ledc_set_duty(
            ledc_mode_t_LEDC_LOW_SPEED_MODE,
            LEDC_CHANNEL,
            1023 * percent.min(100) / 100,
        );
        ledc_update_duty(ledc_mode_t_LEDC_LOW_SPEED_MODE, LEDC_CHANNEL);
    }
}

fn backlight_setup() -> Result<(), EspError> {
    unsafe {
        let mut timer: ledc_timer_config_t = core::mem::zeroed();
        timer.speed_mode = ledc_mode_t_LEDC_LOW_SPEED_MODE;
        timer.duty_resolution = ledc_timer_bit_t_LEDC_TIMER_10_BIT;
        timer.timer_num = LEDC_TIMER;
        timer.freq_hz = 20_000;
        timer.clk_cfg = soc_periph_ledc_clk_src_legacy_t_LEDC_AUTO_CLK;
        check(ledc_timer_config(&timer), "backlight timer")?;
        let mut channel: ledc_channel_config_t = core::mem::zeroed();
        channel.gpio_num = BACKLIGHT;
        channel.speed_mode = ledc_mode_t_LEDC_LOW_SPEED_MODE;
        channel.channel = LEDC_CHANNEL;
        channel.timer_sel = LEDC_TIMER;
        check(ledc_channel_config(&channel), "backlight channel")
    }
}

struct PanelIo(esp_lcd_panel_io_handle_t);

impl PanelIo {
    fn send(&self, command: u8, data: &[u8]) -> Result<(), EspError> {
        let data_ptr = if data.is_empty() {
            core::ptr::null()
        } else {
            data.as_ptr().cast()
        };
        check(
            unsafe { esp_lcd_panel_io_tx_param(self.0, command.into(), data_ptr, data.len()) },
            "panel command",
        )
    }

    /// The order of the vendor's driver.
    fn init(&self) -> Result<(), EspError> {
        self.send(0xFF, &[0x98, 0x81, 0x01])?; // command page 1
        let mut id = [0_u8; 3];
        for (register, byte) in (0..).zip(&mut id) {
            let to = byte as *mut u8 as *mut c_void;
            check(
                unsafe { esp_lcd_panel_io_rx_param(self.0, register, to, 1) },
                "panel ID",
            )?;
        }
        info!("panel ID {id:02X?}"); // 98 81 5C
        self.send(0xB7, &[0x03])?; // two data lanes
        self.send(0xFF, &[0x98, 0x81, 0x00])?; // command page 0
        self.send(0x11, &[])?; // leave sleep
        sleep_ms(120);
        self.send(0x36, &[0x00])?; // RGB order
        self.send(0x3A, &[0x55])?; // RGB565
        for &(command, data, delay_ms) in ILI9881C_INIT {
            self.send(command, data)?;
            if delay_ms > 0 {
                sleep_ms(delay_ms.into());
            }
        }
        Ok(())
    }
}
