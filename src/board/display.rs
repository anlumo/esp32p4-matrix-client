//! The 7" panel: ILI9881C over MIPI-DSI, 720x1280, used in landscape.
//!
//! There are two framebuffers in PSRAM. Slint draws into the one that is not on
//! the glass, already turned to the panel's orientation; `show` then makes the
//! driver scan out that one from the next refresh on. Nothing is copied and no
//! half-drawn picture is visible.
//!
//! While it sleeps, the panel has only its registers, and the chip has neither the
//! framebuffers nor the connection to it.

use core::ffi::c_void;
use core::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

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

/// What the panel needs after the command to sleep and the one to wake up.
const CHANGE: Duration = Duration::from_millis(120);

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

fn sleep_ms(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// The connection to the panel, with the framebuffers.
struct Link {
    supply: esp_ldo_channel_handle_t,
    bus: esp_lcd_dsi_bus_handle_t,
    io: PanelIo,
    panel: esp_lcd_panel_handle_t,
    buffers: [*mut u16; 2],
}

impl Link {
    fn open() -> Result<Self, EspError> {
        unsafe {
            // The DSI PHY is supplied by the chip's own regulator.
            let mut supply = core::ptr::null_mut();
            let mut config: esp_ldo_channel_config_t = core::mem::zeroed();
            config.chan_id = 3;
            config.voltage_mv = 2500;
            check(
                esp_ldo_acquire_channel(&config, &mut supply),
                "DSI PHY supply",
            )?;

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
            Ok(Self {
                supply,
                bus,
                io: PanelIo(io),
                panel,
                buffers: buffers.map(|b| b.cast()),
            })
        }
    }

    /// From now on, the first framebuffer is sent to the panel all the time.
    fn start_video(&self) -> Result<(), EspError> {
        check(
            unsafe { esp_lcd_panel_init(self.panel) },
            "start of the video",
        )
    }

    fn close(self) {
        // Errors are in the log.
        unsafe {
            let _ = check(esp_lcd_panel_del(self.panel), "end of the video");
            let _ = check(esp_lcd_panel_io_del(self.io.0), "end of the DSI commands");
            let _ = check(esp_lcd_del_dsi_bus(self.bus), "end of the DSI bus");
            let _ = check(esp_ldo_release_channel(self.supply), "DSI PHY supply");
        }
    }
}

pub struct Display {
    /// `None` while it sleeps.
    link: Option<Link>,
    /// The buffer that is not on the glass.
    back: usize,
    /// Value of `REFRESHES` when the buffers were swapped. The old one is read
    /// until the count goes up.
    swapped_at: Option<u32>,
    /// When the panel can switch on.
    ready_at: Instant,
}

impl Display {
    pub fn new() -> Result<Self, EspError> {
        backlight_setup()?;
        let link = Link::open()?;
        unsafe {
            let mut config: gpio_config_t = core::mem::zeroed();
            config.pin_bit_mask = 1 << RESET;
            config.mode = gpio_mode_t_GPIO_MODE_OUTPUT;
            check(gpio_config(&config), "panel reset pin")?;
        }
        link.io.reset()?;
        link.start_video()?;
        link.io.send(DISPLAY_ON, &[])?;
        info!("display ready, {PANEL_W}x{PANEL_H}, two framebuffers");
        Ok(Self {
            link: Some(link),
            back: 1,
            swapped_at: None,
            ready_at: Instant::now(),
        })
    }

    /// Switch the panel off. The backlight has to be off already, and nothing may be drawn
    /// before [`Self::wake`].
    pub fn sleep(&mut self) {
        let Some(link) = self.link.take() else { return };
        // An error is in the log, and all of it is set up again later.
        let _ = link
            .io
            .send(DISPLAY_OFF, &[])
            .and_then(|_| link.io.send(SLEEP_IN, &[]));
        // It still needs the video for that.
        std::thread::sleep(CHANGE);
        link.close();
    }

    /// Get the panel ready. Both framebuffers are black. The first picture has to be
    /// followed by [`Self::switch_on`].
    pub fn wake(&mut self) -> Result<(), EspError> {
        let link = Link::open()?;
        if link.io.is_set_up()? {
            link.io.send(SLEEP_OUT, &[])?;
            self.ready_at = Instant::now() + CHANGE;
        } else {
            warn!("the panel has forgotten everything");
            link.io.reset()?;
        }
        link.start_video()?;
        (self.link, self.back, self.swapped_at) = (Some(link), 1, None);
        Ok(())
    }

    /// Wait until the picture is on the glass.
    pub fn switch_on(&mut self) {
        std::thread::sleep(self.ready_at.saturating_duration_since(Instant::now()));
        if let Some(link) = &self.link {
            let _ = link.io.send(DISPLAY_ON, &[]);
        }
        self.await_refresh();
    }

    fn await_refresh(&mut self) {
        let Some(at) = self.swapped_at.take() else {
            return;
        };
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

    /// The buffer to draw the next picture into, once the glass is done with it.
    pub fn back_buffer(&mut self) -> &mut [u16] {
        self.await_refresh();
        let Some(link) = &self.link else {
            return &mut [];
        };
        // SAFETY: the driver allocated a whole picture, and it is not on the glass.
        unsafe { core::slice::from_raw_parts_mut(link.buffers[self.back], PANEL_W * PANEL_H) }
    }

    /// Let the PPA draw videos into the back buffer, the preview on top. `changed` are the
    /// panel lines that were drawn since the last [`Display::show`]. Afterwards all is in
    /// the memory, so nothing is left for `show` to write back.
    pub fn paint(
        &mut self,
        ppa: &Ppa,
        shared: Option<&Shared>,
        preview: Option<&Picture>,
        changed: &Range<usize>,
    ) {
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
        // Errors are in the log.
        if let Some(picture) = shared {
            let _ = ppa.show(picture, buffer);
        }
        if let Some(Picture { frame, covers }) = preview {
            let _ = ppa.preview((frame.pixels(), frame.mode()), covers, buffer);
        }
    }

    /// Put the back buffer on the glass. Only its panel lines `lines` were
    /// changed and have to be written back from the cache.
    pub fn show(&mut self, lines: Range<usize>) {
        let Some(link) = &self.link else { return };
        let rc = unsafe {
            esp_lcd_panel_draw_bitmap(
                link.panel,
                0,
                lines.start as i32,
                PANEL_W as i32,
                lines.end as i32,
                link.buffers[self.back].cast(),
            )
        };
        let _ = check(rc, "swap of the framebuffers");
        self.swapped_at = Some(REFRESHES.load(Ordering::Relaxed));
        self.back ^= 1;
    }

    /// The picture on the glass; `None` while it is dark.
    #[cfg(feature = "remote")]
    pub fn front_buffer(&self) -> Option<&[u16]> {
        let link = self.link.as_ref()?;
        // SAFETY: as in `back_buffer`; nobody writes to it now.
        Some(unsafe { core::slice::from_raw_parts(link.buffers[self.back ^ 1], PANEL_W * PANEL_H) })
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

const SLEEP_IN: u8 = 0x10;
const SLEEP_OUT: u8 = 0x11;
const DISPLAY_OFF: u8 = 0x28;
const DISPLAY_ON: u8 = 0x29;
/// Command page 0 has the standard commands.
const PAGE: u8 = 0xFF;
/// A register of page 1 and the value it has from `ILI9881C_INIT`, which is not that after
/// a reset.
const KNOWN: (u8, u8) = (0x53, 0x71);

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

    /// Only before the start of the video.
    fn read(&self, register: u8) -> Result<u8, EspError> {
        let mut value = 0_u8;
        let to = (&raw mut value).cast();
        check(
            unsafe { esp_lcd_panel_io_rx_param(self.0, register.into(), to, 1) },
            "panel register",
        )?;
        Ok(value)
    }

    /// Whether the panel has kept its registers.
    fn is_set_up(&self) -> Result<bool, EspError> {
        self.send(PAGE, &[0x98, 0x81, 0x01])?;
        let (register, value) = KNOWN;
        let found = self.read(register)?;
        self.send(PAGE, &[0x98, 0x81, 0x00])?;
        Ok(found == value)
    }

    fn reset(&self) -> Result<(), EspError> {
        for (level, ms) in [(1, 5), (0, 10), (1, 120)] {
            unsafe { gpio_set_level(RESET, level) };
            sleep_ms(ms);
        }
        self.init()
    }

    /// The order of the vendor's driver.
    fn init(&self) -> Result<(), EspError> {
        self.send(PAGE, &[0x98, 0x81, 0x01])?;
        let id = [self.read(0)?, self.read(1)?, self.read(2)?];
        info!("panel ID {id:02X?}"); // 98 81 5C
        self.send(0xB7, &[0x03])?; // two data lanes
        self.send(PAGE, &[0x98, 0x81, 0x00])?;
        self.send(SLEEP_OUT, &[])?;
        std::thread::sleep(CHANGE);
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
