//! The PPA (pixel processing accelerator) scales, turns and converts pictures of the
//! camera without the CPU.
//!
//! The camera is mounted on its side: its pictures are 1280x720, and upright they are
//! 720x1280. Everything here comes out upright. Sizes are in sixteenths of that, because
//! the PPA scales in such steps.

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
    /// An upright picture of 45x80 pixels times `sixteenths`, with the top left corner at
    /// a point of the turned screen.
    pub fn new(sixteenths: usize, (x, y): (usize, usize)) -> Result<Self, EspError> {
        let (w, h) = (HEIGHT / 16 * sixteenths, WIDTH / 16 * sixteenths);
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

/// For a small preview the PPA reads only every third line of the camera's picture: that
/// takes a third of the time, and U and V lines still take turns.
const SKIP: usize = 3;

/// Width and height of an upright picture for the encoder. It works in blocks of 16x16,
/// so the width is rounded down: 176x320, 352x640, 528x960 or 720x1280 for 4, 8, 12 or 16
/// sixteenths. Other sizes do not come out even.
pub fn video_size(sixteenths: usize) -> (usize, usize) {
    assert!(matches!(sixteenths, 4 | 8 | 12 | 16));
    (HEIGHT / 16 * sixteenths / 16 * 16, WIDTH / 16 * sixteenths)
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
    pub fn draw(&self, frame: &Frame, picture: &mut Arc<Picture>) -> Option<Result<(), EspError>> {
        let picture = Arc::get_mut(picture)?;
        let mut job = job(frame, picture.w as f32 / WIDTH as f32);
        if job.scale_y * SKIP as f32 <= 1.0 {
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
        // The panel is mounted on its side too, but the other way round. Half a turn, and
        // left and right swapped (the panel's y axis), is the same as this alone.
        job.mirror_x = true;
        Some(self.run(&job))
    }

    /// An upright picture for the encoder, with the size of [`video_size`]. Not mirrored,
    /// so that others can read what is held into the camera.
    pub fn turn(
        &self,
        frame: &Frame,
        to: &mut DmaBuffer,
        sixteenths: usize,
    ) -> Result<(), EspError> {
        let (width, height) = video_size(sixteenths);
        let mut job = job(frame, sixteenths as f32 / 16.0);
        // What the rounded width has less is cut off on both sides.
        let used = width * 16 / sixteenths;
        job.in_.block_h = used as u32;
        job.in_.block_offset_y = ((HEIGHT - used) / 2) as u32;
        job.out.buffer = to.start().cast();
        job.out.buffer_size = to.len() as u32;
        job.out.pic_w = width as u32;
        job.out.pic_h = height as u32;
        job.out.__bindgen_anon_1.srm_cm = ppa_srm_color_mode_t_PPA_SRM_COLOR_MODE_YUV420;
        // It counts counter-clockwise. Checked on the glass with the preview.
        job.rotation_angle = ppa_srm_rotation_angle_t_PPA_SRM_ROTATION_ANGLE_90;
        self.run(&job)
    }

    fn run(&self, job: &ppa_srm_oper_config_t) -> Result<(), EspError> {
        check(unsafe { ppa_do_scale_rotate_mirror(self.0, job) }, "PPA")
    }
}

/// The whole picture of the camera, only scaled.
fn job(frame: &Frame, scale: f32) -> ppa_srm_oper_config_t {
    // SAFETY: zeros are valid, and mean BT.601 with values from 16 to 235.
    let mut job: ppa_srm_oper_config_t = unsafe { core::mem::zeroed() };
    job.in_.buffer = frame.pixels().start().cast();
    job.in_.pic_w = WIDTH as u32;
    job.in_.pic_h = HEIGHT as u32;
    job.in_.block_w = WIDTH as u32;
    job.in_.block_h = HEIGHT as u32;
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
