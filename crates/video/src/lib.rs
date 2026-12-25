//! The video of the others in a call, without the hardware: [`Decoder`] makes pictures
//! from the VP8 frames of one participant. It never waits, and every frame has to go
//! through it, also when the picture is not shown, because the next one builds on it.
//!
//! Element Call sends VP8 unless told otherwise; the ESP32-P4 has no decoder for it.

pub use vp8_decoder::Picture;
pub use vp8_decoder::ivf;

/// The largest picture that is accepted. The sender decides about the size, and four
/// pictures have to fit into the memory (5.5 MB).
pub const MOST_PIXELS: u64 = 1280 * 720;

/// Something is missing or broken: ask the sender for a picture that stands for itself.
/// Until it comes, all others are refused with this too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyFrameWanted;

pub struct Decoder {
    vp8: vp8_decoder::Decoder,
    /// Nothing can be decoded before the next key frame.
    broken: bool,
    /// How many frames were left out because a key frame was missing.
    pub skipped: u32,
}

impl Default for Decoder {
    fn default() -> Self {
        let mut vp8 = vp8_decoder::Decoder::new();
        vp8.set_max_pixels(MOST_PIXELS);
        Self {
            vp8,
            broken: true,
            skipped: 0,
        }
    }
}

impl Decoder {
    /// The next frame of the stream. `gap`: something is missing before it. `None` is a
    /// frame that is only there for later ones.
    pub fn decode(
        &mut self,
        frame: &[u8],
        gap: bool,
    ) -> Result<Option<Picture<'_>>, KeyFrameWanted> {
        // The first bit is 0 for a key frame.
        let key = frame.first().is_some_and(|byte| byte & 1 == 0);
        self.broken |= gap;
        if self.broken && !key {
            self.skipped += 1;
            return Err(KeyFrameWanted);
        }
        // The decoder itself would go on after a frame that it could not read.
        let picture = self.vp8.decode(frame);
        self.broken = picture.is_err();
        picture.map_err(|_| {
            self.skipped += 1;
            KeyFrameWanted
        })
    }
}
