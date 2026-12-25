//! Frame buffers and the public picture types.

/// Bytes that begin at a multiple of 64, for vector units and caches.
#[derive(Clone, Default)]
pub(crate) struct Bytes(Vec<Line>);

#[derive(Clone, Copy)]
#[repr(C, align(64))]
struct Line([u8; 64]);

impl core::ops::Deref for Bytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: a `Line` is 64 bytes and nothing else.
        unsafe { core::slice::from_raw_parts(self.0.as_ptr().cast(), self.0.len() * 64) }
    }
}

impl core::ops::DerefMut for Bytes {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above.
        unsafe { core::slice::from_raw_parts_mut(self.0.as_mut_ptr().cast(), self.0.len() * 64) }
    }
}

/// One plane of a frame buffer. Rows begin at multiples of 16, and there is a line more
/// at the end, because vector units read whole vectors.
#[derive(Clone, Default)]
pub(crate) struct Plane {
    pub(crate) data: Bytes,
    pub(crate) w: usize,
    pub(crate) h: usize,
    pub(crate) stride: usize,
}

impl Plane {
    fn new(w: usize, h: usize) -> Self {
        let stride = w.next_multiple_of(16);
        Plane {
            data: Bytes(vec![Line([0; 64]); (stride * h).div_ceil(64) + 1]),
            w,
            h,
            stride,
        }
    }
}

/// A decoded frame at the macroblock-aligned coded size.
#[derive(Clone, Default)]
pub(crate) struct FrameBuf {
    pub(crate) y: Plane,
    pub(crate) u: Plane,
    pub(crate) v: Plane,
}

impl FrameBuf {
    pub(crate) fn new(mb_cols: usize, mb_rows: usize) -> Self {
        FrameBuf {
            y: Plane::new(mb_cols * 16, mb_rows * 16),
            u: Plane::new(mb_cols * 8, mb_rows * 8),
            v: Plane::new(mb_cols * 8, mb_rows * 8),
        }
    }
}

/// A borrowed planar YUV 4:2:0 (I420) picture.
///
/// The decoder returns one; the encoder takes one. Chroma planes are
/// `(width + 1) / 2` by `(height + 1) / 2`.
#[derive(Clone, Copy, Debug)]
pub struct Picture<'a> {
    /// Display width in pixels.
    pub width: u32,
    /// Display height in pixels.
    pub height: u32,
    /// The luma plane; row `r` starts at `r * y_stride`.
    pub y: &'a [u8],
    /// The Cb plane; row `r` starts at `r * uv_stride`.
    pub u: &'a [u8],
    /// The Cr plane; row `r` starts at `r * uv_stride`.
    pub v: &'a [u8],
    /// Bytes between luma rows.
    pub y_stride: usize,
    /// Bytes between chroma rows.
    pub uv_stride: usize,
}

impl<'a> Picture<'a> {
    /// Width of the chroma planes.
    pub fn chroma_width(&self) -> u32 {
        self.width.div_ceil(2)
    }

    /// Height of the chroma planes.
    pub fn chroma_height(&self) -> u32 {
        self.height.div_ceil(2)
    }

    /// Wraps a tightly packed I420 buffer (Y, then U, then V, no padding).
    /// Returns `None` if `data` is shorter than such a picture needs.
    pub fn from_i420(data: &'a [u8], width: u32, height: u32) -> Option<Picture<'a>> {
        let (w, h) = (width as usize, height as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let y_len = w * h;
        let c_len = cw * ch;
        if width == 0 || height == 0 || data.len() < y_len + 2 * c_len {
            return None;
        }
        Some(Picture {
            width,
            height,
            y: &data[..y_len],
            u: &data[y_len..y_len + c_len],
            v: &data[y_len + c_len..y_len + 2 * c_len],
            y_stride: w,
            uv_stride: cw,
        })
    }

    /// Appends the picture to `out` as tightly packed I420 (Y, U, V).
    pub fn write_i420(&self, out: &mut Vec<u8>) {
        let (w, h) = (self.width as usize, self.height as usize);
        let (cw, ch) = (self.chroma_width() as usize, self.chroma_height() as usize);
        out.reserve(w * h + 2 * cw * ch);
        for r in 0..h {
            out.extend_from_slice(&self.y[r * self.y_stride..r * self.y_stride + w]);
        }
        for plane in [self.u, self.v] {
            for r in 0..ch {
                out.extend_from_slice(&plane[r * self.uv_stride..r * self.uv_stride + cw]);
            }
        }
    }

    /// Writes the picture as the ESP32-P4's hardware takes it: rows "U Y Y U Y Y ..." and
    /// "V Y Y V Y Y ..." in turns, `width` * 3 / 2 bytes each. The size has to be even.
    pub fn write_packed(&self, out: &mut [u8]) {
        let (w, h) = (self.width as usize & !1, self.height as usize & !1);
        for (r, to) in out.chunks_exact_mut(w * 3 / 2).take(h).enumerate() {
            let y = &self.y[r * self.y_stride..][..w];
            let uv = if r % 2 == 0 { self.u } else { self.v };
            let uv = &uv[r / 2 * self.uv_stride..][..w / 2];
            pack_row(y, uv, to);
        }
    }

    /// The picture as a new, tightly packed I420 buffer.
    pub fn to_i420(&self) -> Vec<u8> {
        let mut v = Vec::new();
        self.write_i420(&mut v);
        v
    }
}

fn pack_row(y: &[u8], uv: &[u8], to: &mut [u8]) {
    #[cfg(vp8_pie)]
    if crate::pie::pack_row(y, uv, to) {
        return;
    }
    for ((to, uv), y) in to.chunks_exact_mut(3).zip(uv).zip(y.chunks_exact(2)) {
        to.copy_from_slice(&[*uv, y[0], y[1]]);
    }
}
