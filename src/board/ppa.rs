//! The PPA (pixel processing accelerator) scales, turns and converts pictures of the
//! camera without the CPU.

use std::sync::Arc;

use esp_idf_svc::sys::*;

use super::camera::{Frame, HEIGHT, WIDTH};
use super::check;
use super::display::PANEL_H;
use super::memory::DmaBuffer;

/// A small picture for the screen, already turned to the panel's orientation (RGB565).
pub struct Picture {
    pixels: DmaBuffer,
    /// Place on the panel.
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Picture {
    /// `sixteenths` of the size of the camera's picture, with the top left corner at a
    /// point of the turned screen.
    pub fn new(sixteenths: usize, (x, y): (usize, usize)) -> Result<Self, EspError> {
        let (w, h) = size(sixteenths);
        Ok(Self {
            pixels: DmaBuffer::new(w * h * 2)?,
            x: y,
            y: PANEL_H.saturating_sub(x + w),
            w: h,
            h: w,
        })
    }

    pub fn rows(&self) -> impl Iterator<Item = &[u16]> {
        let pixels = self.pixels.start().cast::<u16>().cast_const();
        // SAFETY: allocated with this size, and aligned to whole cache lines.
        unsafe { core::slice::from_raw_parts(pixels, self.w * self.h) }.chunks_exact(self.w)
    }
}

/// A picture in the format of the camera.
#[derive(Clone, Copy)]
pub struct Yuv<'a> {
    pub pixels: &'a DmaBuffer,
    pub width: usize,
    pub height: usize,
}

/// For a small preview the PPA reads only every third line of a large picture: that takes
/// a third of the time, and U and V lines still take turns.
const SKIP: usize = 3;

impl<'a> From<&'a Frame> for Yuv<'a> {
    fn from(frame: &'a Frame) -> Self {
        Self {
            pixels: frame.pixels(),
            width: WIDTH,
            height: HEIGHT,
        }
    }
}

/// Width and height of a picture with this many sixteenths of the full size.
pub fn size(sixteenths: usize) -> (usize, usize) {
    (WIDTH / 16 * sixteenths, HEIGHT / 16 * sixteenths)
}

pub struct Ppa(ppa_client_handle_t);
// SAFETY: the driver locks the hardware.
unsafe impl Send for Ppa {}

impl Ppa {
    pub fn new() -> Result<Self, EspError> {
        let mut client = core::ptr::null_mut();
        unsafe {
            let mut config: ppa_client_config_t = core::mem::zeroed();
            config.oper_type = ppa_operation_t_PPA_OPERATION_SRM;
            config.max_pending_trans_num = 1;
            check(ppa_register_client(&config, &mut client), "PPA")?;
        }
        Ok(Self(client))
    }

    /// Mirrored, as everybody knows their own face. `None` while the screen still uses
    /// `picture`.
    pub fn draw(&self, from: Yuv, picture: &mut Arc<Picture>) -> Option<Result<(), EspError>> {
        let picture = Arc::get_mut(picture)?;
        let mut job = job(from, picture.h);
        if job.scale_y * SKIP as f32 <= 1.0 && from.height.is_multiple_of(2 * SKIP) {
            // Lines that are three times as long, of which only the first part is used
            job.in_.pic_w *= SKIP as u32;
            job.in_.pic_h /= SKIP as u32;
            job.in_.block_h /= SKIP as u32;
            job.scale_y *= SKIP as f32;
        }
        job.out.buffer = picture.pixels.start().cast();
        job.out.buffer_size = picture.pixels.len() as u32;
        job.out.pic_w = picture.w as u32;
        job.out.pic_h = picture.h as u32;
        job.out.__bindgen_anon_1.srm_cm = ppa_srm_color_mode_t_PPA_SRM_COLOR_MODE_RGB565;
        job.rotation_angle = ppa_srm_rotation_angle_t_PPA_SRM_ROTATION_ANGLE_90;
        // Counted after the turn, where the width of the picture is the y axis.
        job.mirror_y = true;
        Some(self.run(&job))
    }

    /// A smaller picture in the format of the camera. `to` may have more lines.
    pub fn shrink(
        &self,
        from: Yuv,
        to: &mut DmaBuffer,
        (width, lines): (usize, usize),
    ) -> Result<(), EspError> {
        let mut job = job(from, width);
        job.out.buffer = to.start().cast();
        job.out.buffer_size = to.len() as u32;
        job.out.pic_w = width as u32;
        job.out.pic_h = lines as u32;
        job.out.__bindgen_anon_1.srm_cm = ppa_srm_color_mode_t_PPA_SRM_COLOR_MODE_YUV420;
        self.run(&job)
    }

    fn run(&self, job: &ppa_srm_oper_config_t) -> Result<(), EspError> {
        check(unsafe { ppa_do_scale_rotate_mirror(self.0, job) }, "PPA")
    }
}

fn job(from: Yuv, width: usize) -> ppa_srm_oper_config_t {
    let scale = width as f32 / from.width as f32;
    // SAFETY: zeros are valid, and mean BT.601 with values from 16 to 235.
    let mut job: ppa_srm_oper_config_t = unsafe { core::mem::zeroed() };
    job.in_.buffer = from.pixels.start().cast();
    job.in_.pic_w = from.width as u32;
    job.in_.pic_h = from.height as u32;
    job.in_.block_w = from.width as u32;
    job.in_.block_h = from.height as u32;
    job.in_.__bindgen_anon_1.srm_cm = ppa_srm_color_mode_t_PPA_SRM_COLOR_MODE_YUV420;
    job.scale_x = scale;
    job.scale_y = scale;
    job.mode = ppa_trans_mode_t_PPA_TRANS_MODE_BLOCKING;
    job
}

impl Drop for Ppa {
    fn drop(&mut self) {
        let _ = check(unsafe { ppa_unregister_client(self.0) }, "PPA");
    }
}
