//! The PPA (pixel processing accelerator) scales, turns and converts pictures of the
//! camera and of the others in a call without the CPU.
//!
//! The camera is mounted on its side: its pictures are 1280x720 or 640x360, and upright
//! they are portraits. Everything here comes out upright. Sizes are in sixteenths of
//! 720x1280, because the PPA scales in such steps.

use std::sync::Arc;

use esp_idf_svc::sys::*;

use super::camera::Mode;
use super::check;
use super::display::{PANEL_H, PANEL_W};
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
        let (w, h) = (45 * sixteenths, 80 * sixteenths);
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

/// A part of the turned screen, in pixels.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

/// A picture of somebody else, upright, in the format of the camera. The PPA draws it
/// straight into the framebuffer, because large pictures take the CPU long to copy.
pub struct Shared {
    pixels: DmaBuffer,
    width: usize,
    height: usize,
    /// How much larger it gets on the screen.
    sixteenths: usize,
    /// What it covers there.
    pub covers: Area,
}

impl Shared {
    /// In the middle of `area`, as large as it fits. Width and height have to be even.
    pub fn new((width, height): (usize, usize), area: Area) -> Result<Self, EspError> {
        let scale = (area.w * 16 / width).min(area.h * 16 / height).max(1);
        let (w, h) = (width * scale / 16, height * scale / 16);
        Ok(Self {
            pixels: DmaBuffer::new(width * height * 3 / 2)?,
            width,
            height,
            sixteenths: scale,
            covers: Area {
                x: area.x + area.w.saturating_sub(w) / 2,
                y: area.y + area.h.saturating_sub(h) / 2,
                w,
                h,
            },
        })
    }

    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// The PPA's driver writes the cache back.
    pub fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.pixels
    }

    /// The lines of the panel that it covers.
    pub fn lines(&self) -> core::ops::Range<usize> {
        let end = PANEL_H.saturating_sub(self.covers.x);
        end.saturating_sub(self.covers.w)..end
    }
}

/// For a preview that is much smaller the PPA reads only every third line of the camera's picture: that
/// takes a third of the time, and U and V lines still take turns.
const SKIP: usize = 3;

/// Width and height of an upright picture for the encoder. It works in blocks of 16x16,
/// so the width is rounded down: 176x320, 352x640, 528x960 or 720x1280 for 4, 8, 12 or 16
/// sixteenths. Other sizes do not come out even.
pub fn video_size(sixteenths: usize) -> (usize, usize) {
    assert!(matches!(sixteenths, 4 | 8 | 12 | 16));
    (45 * sixteenths / 16 * 16, 80 * sixteenths)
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

    /// Into a framebuffer. Of the lines that `picture` covers, nothing may be left in the
    /// cache only: the driver throws that away.
    pub fn show(&self, picture: &Shared, buffer: &mut [u16]) -> Result<(), EspError> {
        assert!(buffer.len() == PANEL_W * PANEL_H);
        let scale = picture.sixteenths as f32 / 16.0;
        let mut job = job(&picture.pixels, (picture.width, picture.height), scale);
        job.out.buffer = buffer.as_mut_ptr().cast();
        job.out.buffer_size = size_of_val(buffer) as u32;
        job.out.pic_w = PANEL_W as u32;
        job.out.pic_h = PANEL_H as u32;
        job.out.block_offset_x = picture.covers.y as u32;
        job.out.block_offset_y = picture.lines().start as u32;
        job.out.__bindgen_anon_1.srm_cm = ppa_srm_color_mode_t_PPA_SRM_COLOR_MODE_RGB565;
        // Counter-clockwise, as Slint's `Rotate270` in screen.rs.
        job.rotation_angle = ppa_srm_rotation_angle_t_PPA_SRM_ROTATION_ANGLE_90;
        self.run(&job)
    }

    /// Mirrored, as everybody knows their own face. `None` while the screen still uses
    /// `picture`.
    pub fn draw(
        &self,
        (frame, mode): (&DmaBuffer, Mode),
        picture: &mut Arc<Picture>,
    ) -> Option<Result<(), EspError>> {
        let picture = Arc::get_mut(picture)?;
        let (width, height) = (mode.width(), mode.height());
        let mut job = job(frame, (width, height), picture.w as f32 / width as f32);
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
        (frame, mode): (&DmaBuffer, Mode),
        to: &mut DmaBuffer,
        sixteenths: usize,
    ) -> Result<(), EspError> {
        let (width, height) = video_size(sixteenths);
        let size = (mode.width(), mode.height());
        let mut job = job(frame, size, height as f32 / size.0 as f32);
        // What the rounded width has less is cut off on both sides.
        let used = width * size.0 / height;
        job.in_.block_h = used as u32;
        job.in_.block_offset_y = ((size.1 - used) / 2) as u32;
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

/// The whole picture, only scaled.
fn job(pixels: &DmaBuffer, (w, h): (usize, usize), scale: f32) -> ppa_srm_oper_config_t {
    // SAFETY: zeros are valid, and mean BT.601 with values from 16 to 235.
    let mut job: ppa_srm_oper_config_t = unsafe { core::mem::zeroed() };
    job.in_.buffer = pixels.start().cast();
    job.in_.pic_w = w as u32;
    job.in_.pic_h = h as u32;
    job.in_.block_w = w as u32;
    job.in_.block_h = h as u32;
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
