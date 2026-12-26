//! The H.264 encoder in the chip: Constrained Baseline (profile 42C0), only I and P
//! pictures, one slice per picture, Annex B. Every key frame starts with SPS and PPS. The
//! level follows from size and rate: 3.0 for 352x640, 3.1 for 720x1280 at 30 per second.
//!
//! There is a key frame at the start, after an error and when somebody asks for it. They
//! are so large (32 KB for the coloured bars) that a call needs up to 2 s to send one,
//! and the picture stands still for the others until then. The original of the encoder
//! makes one after 255 pictures at the latest, hence vendor/esp-h264-endless.

use esp_idf_svc::sys::*;
use log::error;

use super::memory::DmaBuffer;

/// Best and worst quality (quantisation) the rate control may choose. It goes too far in
/// both directions: with 20 as the best, the noise of a dim room gave pictures of 340 kbit,
/// and hardly anything was left for the next 15. With 32 they stay below 75.
const QUALITY: core::ops::RangeInclusive<u8> = 32..=46;

pub struct Packet {
    pub data: Vec<u8>,
    pub key: bool,
    /// When the last line of the picture came from the camera, and when the packet was
    /// complete. Microseconds since the start of the chip.
    pub captured: i64,
    pub encoded: i64,
}

pub struct Encoder {
    encoder: esp_h264_enc_handle_t,
    settings: esp_h264_enc_param_hw_handle_t,
    output: DmaBuffer,
    input_bytes: usize,
}

// SAFETY: the handles may be used by any task, one at a time.
unsafe impl Send for Encoder {}

fn check(rc: esp_h264_err_t, what: &str) -> Result<(), EspError> {
    if rc == esp_h264_err_t_ESP_H264_ERR_OK {
        return Ok(());
    }
    error!("{what}: H.264 error {rc}");
    Err(EspError::from_infallible::<ESP_FAIL>())
}

impl Encoder {
    /// Width and height have to be multiples of 16, the size of its blocks.
    pub fn new(
        (width, height): (usize, usize),
        fps: u32,
        bits_per_second: u32,
    ) -> Result<Self, EspError> {
        assert!(width.is_multiple_of(16) && height.is_multiple_of(16));
        let input_bytes = width * height * 3 / 2;
        let mut new = Self {
            encoder: core::ptr::null_mut(),
            settings: core::ptr::null_mut(),
            // Even the best quality takes less than half of the raw picture.
            output: DmaBuffer::new(input_bytes / 2)?,
            input_bytes,
        };
        unsafe {
            let mut config: esp_h264_enc_cfg_t = core::mem::zeroed();
            config.pic_type = esp_h264_raw_format_t_ESP_H264_RAW_FMT_O_UYY_E_VYY;
            config.fps = fps as u8;
            config.res.width = width as u16;
            config.res.height = height as u16;
            config.rc.bitrate = bits_per_second;
            config.rc.qp_min = *QUALITY.start();
            config.rc.qp_max = *QUALITY.end();
            check(h264_endless_new(&config, &mut new.encoder), "encoder")?;
            check(
                h264_endless_settings(new.encoder, &mut new.settings),
                "encoder settings",
            )?;
            check(esp_h264_enc_open(new.encoder), "start of the encoder")?;
        }
        Ok(new)
    }

    /// A picture in the format of the camera.
    pub fn encode(&mut self, input: &DmaBuffer, captured: i64) -> Result<Packet, EspError> {
        assert!(input.len() >= self.input_bytes);
        let mut from: esp_h264_enc_in_frame_t = unsafe { core::mem::zeroed() };
        from.raw_data.buffer = input.start();
        from.raw_data.len = self.input_bytes as u32;
        let mut to: esp_h264_enc_out_frame_t = unsafe { core::mem::zeroed() };
        to.raw_data.buffer = self.output.start();
        to.raw_data.len = self.output.len() as u32;
        check(
            unsafe { esp_h264_enc_process(self.encoder, &mut from, &mut to) },
            "encoder",
        )?;
        Ok(Packet {
            data: self.output[..to.length as usize].to_vec(),
            key: to.frame_type == esp_h264_frame_type_t_ESP_H264_FRAME_TYPE_IDR,
            captured,
            encoded: unsafe { esp_timer_get_time() },
        })
    }

    /// Counts from the next picture on.
    pub fn set_bitrate(&mut self, bits_per_second: u32) -> Result<(), EspError> {
        let settings = unsafe { &raw mut (*self.settings).base };
        check(
            unsafe { esp_h264_enc_set_bitrate(settings, bits_per_second) },
            "bit rate",
        )
    }

    /// How many pictures per second share the bit rate. Counts from the next one on.
    pub fn set_rate(&mut self, fps: u32) -> Result<(), EspError> {
        let settings = unsafe { &raw mut (*self.settings).base };
        check(
            unsafe { esp_h264_enc_set_fps(settings, fps.clamp(1, 255) as u8) },
            "picture rate",
        )
    }

    /// The next picture becomes a key frame.
    pub fn request_key_frame(&mut self) -> Result<(), EspError> {
        let settings = unsafe { &raw mut (*self.settings).base };
        check(unsafe { esp_h264_enc_force_idr(settings) }, "key frame")
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if !self.encoder.is_null() {
            // Closes it too.
            let _ = check(unsafe { esp_h264_enc_del(self.encoder) }, "encoder");
        }
    }
}
