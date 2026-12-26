//! Pictures from the camera: MIPI-CSI receiver and ISP (image signal processor). The ISP
//! turns the raw pictures into YUV 4:2:0, the format that the H.264 encoder and the PPA
//! read directly: lines "U Y Y U Y Y ..." and "V Y Y V Y Y ..." in turns, BT.601,
//! values from 16 to 235.
//!
//! The camera is on as long as a [`Camera`] exists.

use core::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use esp_idf_svc::sys::*;
use log::{info, warn};
use p4m_core::exposure::brightness_in_the_middle;

use super::check;
use super::memory::DmaBuffer;
use super::ov5647::{self, Sensor};

pub use super::ov5647::{FPS, LEAST_FPS, Mode};

/// One is being filled, one is in use, one waits, and the screen has up to two.
const BUFFERS: usize = 5;
/// Large pictures take much memory. When all are in use, the next picture is lost.
const LARGE_BUFFERS: usize = 3;
/// A new exposure is there after so many pictures.
pub const EXPOSURE_AFTER: u8 = 3;

/// FreeRTOS queue, because the interrupt uses it too.
struct Queue<T: Copy>(QueueHandle_t, core::marker::PhantomData<T>);

impl<T: Copy> Queue<T> {
    fn new() -> Result<Self, EspError> {
        let queue = unsafe { xQueueGenericCreate(BUFFERS as u32, size_of::<T>() as u32, 0) };
        if queue.is_null() {
            return Err(EspError::from_infallible::<ESP_ERR_NO_MEM>());
        }
        Ok(Self(queue, core::marker::PhantomData))
    }

    /// There is room for all buffers, so this never waits.
    fn send(&self, item: T) {
        unsafe { xQueueGenericSend(self.0, (&raw const item).cast(), 0, 0) };
    }

    fn receive(&self, wait: Duration) -> Option<T> {
        let mut item = core::mem::MaybeUninit::<T>::uninit();
        let ticks = wait.as_millis() as u32 * configTICK_RATE_HZ / 1000;
        let got = unsafe { xQueueReceive(self.0, item.as_mut_ptr().cast(), ticks) };
        // SAFETY: the queue has filled it.
        (got == 1).then(|| unsafe { item.assume_init() })
    }
}

impl<T: Copy> Drop for Queue<T> {
    fn drop(&mut self) {
        unsafe { vQueueDelete(self.0) };
    }
}

#[derive(Clone, Copy)]
struct Done {
    buffer: usize,
    time: i64,
}

struct Pool {
    mode: Mode,
    buffers: Vec<DmaBuffer>,
    free: Queue<usize>,
    done: Queue<Done>,
    /// Pictures for which no buffer was free.
    lost: AtomicU32,
}

// SAFETY: FreeRTOS locks the queues.
unsafe impl Send for Pool {}
unsafe impl Sync for Pool {}

/// Interrupt: where does the next picture go? Without an answer the driver uses a
/// buffer of its own and nobody sees that picture.
unsafe extern "C" fn next_buffer(
    _: esp_cam_ctlr_handle_t,
    transfer: *mut esp_cam_ctlr_trans_t,
    pool: *mut c_void,
) -> bool {
    let (pool, transfer) = unsafe { (&*pool.cast::<Pool>(), &mut *transfer) };
    let (mut index, mut woken) = (0_usize, 0);
    if unsafe { xQueueReceiveFromISR(pool.free.0, (&raw mut index).cast(), &mut woken) } == 1 {
        transfer.buffer = pool.buffers[index].start().cast();
        transfer.buflen = pool.mode.bytes();
    } else {
        pool.lost.fetch_add(1, Ordering::Relaxed);
    }
    woken != 0
}

/// Interrupt: a picture is complete.
unsafe extern "C" fn picture_done(
    _: esp_cam_ctlr_handle_t,
    transfer: *mut esp_cam_ctlr_trans_t,
    pool: *mut c_void,
) -> bool {
    let (pool, transfer) = unsafe { (&*pool.cast::<Pool>(), &*transfer) };
    let start = transfer.buffer.cast::<u8>();
    let mut woken = 0;
    if let Some(buffer) = pool.buffers.iter().position(|b| b.start() == start) {
        let time = unsafe { esp_timer_get_time() };
        let done = Done { buffer, time };
        unsafe { xQueueGenericSendFromISR(pool.done.0, (&raw const done).cast(), &mut woken, 0) };
    }
    woken != 0
}

/// One picture. Its buffer goes back to the camera when this is dropped.
pub struct Frame {
    pool: Arc<Pool>,
    buffer: usize,
    /// When its last line had arrived, in microseconds since the start of the chip.
    pub time: i64,
}

impl Frame {
    pub fn pixels(&self) -> &DmaBuffer {
        &self.pool.buffers[self.buffer]
    }

    pub fn mode(&self) -> Mode {
        self.pool.mode
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        self.pool.free.send(self.buffer);
    }
}

pub struct Camera {
    sensor: Sensor,
    receiver: esp_cam_ctlr_handle_t,
    isp: isp_proc_handle_t,
    pool: Arc<Pool>,
}

// SAFETY: the drivers do not care which task calls them.
unsafe impl Send for Camera {}

impl Camera {
    /// Switch the camera on. The interrupts run on the core of the caller.
    pub fn start(mode: Mode, fps: u32) -> Result<Self, EspError> {
        let sensor = Sensor::find()?;
        let buffers = match mode {
            Mode::Small => BUFFERS,
            Mode::Large => LARGE_BUFFERS,
        };
        let pool = Pool {
            mode,
            buffers: (0..buffers)
                .map(|_| DmaBuffer::new(mode.bytes()))
                .collect::<Result<_, _>>()?,
            free: Queue::new()?,
            done: Queue::new()?,
            lost: AtomicU32::new(0),
        };
        (0..buffers).for_each(|i| pool.free.send(i));
        // From here on `drop` cleans up.
        let mut camera = Self {
            sensor,
            receiver: core::ptr::null_mut(),
            isp: core::ptr::null_mut(),
            pool: Arc::new(pool),
        };
        camera.open_receiver()?;
        camera.open_isp()?;
        check(
            unsafe { esp_cam_ctlr_start(camera.receiver) },
            "camera receiver",
        )?;
        camera.sensor.start(mode, fps)?;
        let (width, height) = (mode.width(), mode.height());
        info!("camera ON, {width}x{height}, {fps} per second");
        Ok(camera)
    }

    /// The supply of the receiver is the one of the display, see [`super::display`].
    fn open_receiver(&mut self) -> Result<(), EspError> {
        let mode = self.pool.mode;
        // The driver wants one more buffer. If it gets none, it does not give the hardware
        // back, and there would be no camera until the next restart.
        let largest = unsafe { heap_caps_get_largest_free_block(MALLOC_CAP_SPIRAM) };
        if largest < mode.bytes() + 4096 {
            warn!("camera: only {} KB in one piece", largest / 1024);
            return Err(EspError::from_infallible::<ESP_ERR_NO_MEM>());
        }
        unsafe {
            let mut config: esp_cam_ctlr_csi_config_t = core::mem::zeroed();
            config.clk_src = soc_periph_mipi_csi_phy_clk_src_t_MIPI_CSI_PHY_CLK_SRC_DEFAULT;
            config.h_res = mode.width() as u32;
            config.v_res = mode.height() as u32;
            config.data_lane_num = ov5647::LANES;
            config.lane_bit_rate_mbps = ov5647::LANE_RATE;
            // The ISP sits in front of the part that writes to the memory.
            config.input_data_color_type = cam_ctlr_color_t_CAM_CTLR_COLOR_YUV420;
            config.output_data_color_type = cam_ctlr_color_t_CAM_CTLR_COLOR_YUV420;
            config.queue_items = 1;
            check(
                esp_cam_new_csi_ctlr(&config, &mut self.receiver),
                "camera receiver",
            )?;
            let callbacks = esp_cam_ctlr_evt_cbs_t {
                on_get_new_trans: Some(next_buffer),
                on_trans_finished: Some(picture_done),
            };
            let pool = Arc::as_ptr(&self.pool).cast_mut().cast();
            check(
                esp_cam_ctlr_register_event_callbacks(self.receiver, &callbacks, pool),
                "camera callbacks",
            )?;
            check(esp_cam_ctlr_enable(self.receiver), "camera receiver")
        }
    }

    /// The values are those of Espressif for this sensor (ov5647_default.json), except
    /// for lens and brightness curve.
    fn open_isp(&mut self) -> Result<(), EspError> {
        let mode = self.pool.mode;
        unsafe {
            let mut config: esp_isp_processor_cfg_t = core::mem::zeroed();
            config.clk_src = soc_periph_isp_clk_src_t_ISP_CLK_SRC_DEFAULT;
            config.clk_hz = 240_000_000;
            config.input_data_source = isp_input_data_source_t_ISP_INPUT_DATA_SOURCE_CSI;
            config.input_data_color_type = isp_color_t_ISP_COLOR_RAW10;
            config.output_data_color_type = isp_color_t_ISP_COLOR_YUV420;
            config.yuv_range = isp_color_range_t_ISP_COLOR_RANGE_LIMIT;
            config.yuv_std = isp_yuv_conv_std_t_ISP_YUV_CONV_STD_BT601;
            config.h_res = mode.width() as u32;
            config.v_res = mode.height() as u32;
            config.bayer_order = color_raw_element_order_t_COLOR_RAW_ELEMENT_ORDER_GBRG;
            check(esp_isp_new_processor(&config, &mut self.isp), "ISP")?;
            check(esp_isp_enable(self.isp), "ISP")?;

            let mut noise: esp_isp_bf_config_t = core::mem::zeroed();
            noise.denoising_level = match mode {
                // Nothing averages the pixels afterwards. More costs visible detail.
                Mode::Small => 7,
                Mode::Large => 5,
            };
            noise.bf_template = [[1, 2, 1], [2, 4, 2], [1, 2, 1]];
            check(esp_isp_bf_configure(self.isp, &noise), "ISP noise filter")?;
            check(esp_isp_bf_enable(self.isp), "ISP noise filter")?;

            let lens = LensColours::new(mode);
            let gains = lens.as_c();
            let config = esp_isp_lsc_config_t {
                gain_array: (&raw const gains).cast_mut(),
            };
            check(esp_isp_lsc_configure(self.isp, &config), "ISP lens")?;
            check(esp_isp_lsc_enable(self.isp), "ISP lens")?;

            // Fixed-point numbers: 4 bits after the point here, 5 and 7 below.
            let mut colours: esp_isp_demosaic_config_t = core::mem::zeroed();
            colours.grad_ratio.val = 2 << 4 | 5;
            check(esp_isp_demosaic_configure(self.isp, &colours), "ISP demosaic")?;
            check(esp_isp_demosaic_enable(self.isp), "ISP demosaic")?;

            let mut matrix: esp_isp_ccm_config_t = core::mem::zeroed();
            matrix.matrix = [
                [2.0000, -0.5459, -0.4541],
                [-0.4751, 1.7696, -0.2945],
                [-0.2002, -0.7998, 2.0000],
            ];
            matrix.saturation = true;
            check(esp_isp_ccm_configure(self.isp, &matrix), "ISP colours")?;
            check(esp_isp_ccm_enable(self.isp), "ISP colours")?;

            let curve = brightness_curve();
            for part in [
                color_component_t_COLOR_COMPONENT_R,
                color_component_t_COLOR_COMPONENT_G,
                color_component_t_COLOR_COMPONENT_B,
            ] {
                check(
                    esp_isp_gamma_configure(self.isp, part, &curve),
                    "ISP brightness",
                )?;
            }
            check(esp_isp_gamma_enable(self.isp), "ISP brightness")?;

            let mut sharp: esp_isp_sharpen_config_t = core::mem::zeroed();
            sharp.h_freq_coeff.val = 14; // 0.425
            sharp.m_freq_coeff.val = 20; // 0.625
            sharp.h_thresh = 56;
            sharp.l_thresh = 10;
            sharp.sharpen_template = [[1, 2, 1], [2, 2, 2], [1, 2, 1]];
            check(esp_isp_sharpen_configure(self.isp, &sharp), "ISP sharpness")?;
            check(esp_isp_sharpen_enable(self.isp), "ISP sharpness")?;

            let mut color: esp_isp_color_config_t = core::mem::zeroed();
            color.color_contrast.val = 134; // 1.05
            color.color_saturation.val = 128;
            check(esp_isp_color_configure(self.isp, &color), "ISP contrast")?;
            check(esp_isp_color_enable(self.isp), "ISP contrast")
        }
    }

    /// Pictures per second, at most [`FPS`].
    pub fn set_rate(&self, fps: u32) -> Result<(), EspError> {
        check(
            self.sensor
                .set_rate(fps)
                .map_or_else(|e| e.code(), |()| ESP_OK),
            "rate of the camera",
        )
    }

    /// The middle of this picture decides about the exposure of the next ones, instead of
    /// the automatics. Returns whether that changed anything.
    pub fn expose_for_the_middle(&self, frame: &Frame) -> Result<bool, EspError> {
        frame.pixels().forget_cached();
        let mode = frame.mode();
        let lines = &frame.pixels()[..mode.bytes()];
        let bright = brightness_in_the_middle(lines, mode.width());
        let next = self.sensor.exposure()?.next(bright);
        if let Some(next) = next {
            self.sensor.expose(next)?;
            #[cfg(feature = "remote")]
            info!("camera: the middle is {bright}, now {next:?}");
        }
        Ok(next.is_some())
    }

    /// The newest picture; older ones that nobody fetched are left out.
    pub fn next(&self, wait: Duration) -> Option<Frame> {
        let mut frame = None;
        let mut wait = wait;
        while let Some(done) = self.pool.done.receive(wait) {
            frame = Some(Frame {
                pool: self.pool.clone(),
                buffer: done.buffer,
                time: done.time,
            });
            wait = Duration::ZERO;
        }
        frame
    }

    /// Is there a newer picture already?
    pub fn is_waiting(&self) -> bool {
        unsafe { uxQueueMessagesWaiting(self.pool.done.0) > 0 }
    }

    /// How many pictures had no buffer since the last call.
    pub fn take_lost(&self) -> u32 {
        self.pool.lost.swap(0, Ordering::Relaxed)
    }

    pub fn state(&self) -> String {
        self.sensor.state().unwrap_or_default()
    }
}

/// The lens lets less red and a little more blue through to the corners; without this the
/// middle of a white wall is pink and its corners are blue-green. Measured on such a wall.
/// The sensor itself corrects the brightness.
struct LensColours {
    red: Vec<isp_lsc_gain_t>,
    green: Vec<isp_lsc_gain_t>,
    blue: Vec<isp_lsc_gain_t>,
}

impl LensColours {
    /// The hardware interpolates between points this far apart.
    const GRID: usize = 64;

    fn new(mode: Mode) -> Self {
        let (width, height) = (mode.width(), mode.height());
        let columns = (width - 1) / Self::GRID + 2;
        let rows = (height - 1) / Self::GRID + 2;
        // `r` is the square of the distance from the middle, 1 in the corners. The factors
        // in front keep the mean of a grey picture grey, as the white balance of the
        // sensor left it, and no gain below 1, or bright spots would get a colour.
        let plane = |factor: f32, a: f32, b: f32| {
            let points = (0..rows).flat_map(|y| (0..columns).map(move |x| (x, y)));
            let gain = points.map(|(x, y)| {
                let x = (x * Self::GRID) as f32 - width as f32 / 2.0;
                let y = (y * Self::GRID) as f32 - height as f32 / 2.0;
                let corner = (width * width + height * height) as f32 / 4.0;
                let r = ((x * x + y * y) / corner).min(1.0);
                // 8 bits after the point
                let val = (factor * (1.0 + a * r + b * r * r) * 256.0) as u32;
                isp_lsc_gain_t { val }
            });
            gain.collect()
        };
        Self {
            red: plane(1.08, 0.67, -0.38),
            green: plane(1.16, 0.0, 0.0),
            blue: plane(1.21, -0.22, 0.20),
        }
    }

    fn as_c(&self) -> esp_isp_lsc_gain_array_t {
        let start = |plane: &Vec<isp_lsc_gain_t>| plane.as_ptr().cast_mut();
        esp_isp_lsc_gain_array_t {
            gain_r: start(&self.red),
            gain_gr: start(&self.green),
            gain_gb: start(&self.green),
            gain_b: start(&self.blue),
        }
    }
}

/// The sensor measures light; screens expect values that follow the eye.
fn brightness_curve() -> isp_gamma_curve_points_t {
    // The hardware wants distances that are powers of two.
    const X: [u8; 16] = [
        4, 8, 16, 24, 32, 48, 64, 80, 96, 112, 128, 160, 192, 224, 240, 255,
    ];
    let mut curve: isp_gamma_curve_points_t = unsafe { core::mem::zeroed() };
    for (point, x) in curve.pt.iter_mut().zip(X) {
        point.x = x;
        point.y = ((f32::from(x) / 255.0).powf(0.6) * 255.0) as u8;
    }
    curve
}

impl Drop for Camera {
    fn drop(&mut self) {
        let _ = check(
            self.sensor.stop().map_or_else(|e| e.code(), |()| ESP_OK),
            "switch the camera off",
        );
        // Let the picture on its way arrive.
        std::thread::sleep(Duration::from_millis(50));
        unsafe {
            if !self.receiver.is_null() {
                // The first fails when it was not started yet, which does not matter.
                esp_cam_ctlr_stop(self.receiver);
                let _ = check(esp_cam_ctlr_disable(self.receiver), "camera receiver");
                let _ = check(esp_cam_ctlr_del(self.receiver), "camera receiver");
            }
            if !self.isp.is_null() {
                let _ = check(esp_isp_disable(self.isp), "ISP");
                let _ = check(esp_isp_del_processor(self.isp), "ISP");
            }
        }
        info!("camera OFF");
    }
}
