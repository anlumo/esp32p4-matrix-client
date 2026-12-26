//! Pictures for the screen, from files that strangers have sent: JPEG, PNG and WebP.
//!
//! Nothing a file says about itself is trusted. A picture is made smaller line by line
//! while it is decoded, so the memory depends on the size on the screen.

mod jpeg;

use std::io::Cursor;
use std::time::{Duration, Instant};

use jpeg::{scaled_size, Jpeg};

/// More would take minutes on the board, whatever the size of the file.
const MAX_PIXELS: usize = 50_000_000;
/// For a file that is made to take long.
const MAX_TIME: Duration = Duration::from_secs(20);
/// Whole pictures, where line by line does not work.
const MAX_BUFFER: usize = 8 << 20;
/// WebP only comes as a whole, and its decoder needs up to 4 more bytes per pixel. Enough
/// for 1.5 megapixels.
const MAX_WEBP: usize = 12 << 20;

/// Ready to be drawn.
#[derive(Clone, PartialEq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub rgb565: Vec<u16>,
}

impl std::fmt::Debug for Pixels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Another one than JPEG, PNG and WebP, or a rare kind of them.
    Format,
    TooLarge,
    Broken,
}

pub type Result<T> = std::result::Result<T, Error>;

/// A decoder in hardware for baseline JPEGs, like that of the ESP32-P4.
pub trait JpegUnit {
    /// Decode a picture that fills this size up to whole blocks, and hand all of it to
    /// `take` as RGB, 3 bytes per pixel and without gaps. False if it cannot; then the
    /// software does it.
    fn decode(&self, jpeg: &[u8], width: usize, height: usize, take: &mut dyn FnMut(&[u8]))
        -> bool;
}

/// Decode a picture and make it fit into this width and height. Small ones stay small.
pub fn decode(data: &[u8], max: (u32, u32), unit: Option<&dyn JpegUnit>) -> Result<Pixels> {
    if data.starts_with(&[0xFF, 0xD8]) {
        decode_jpeg(data, max, unit)
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        decode_png(data, max)
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        decode_webp(data, max)
    } else {
        Err(Error::Format)
    }
}

/// The largest size with these proportions that fits, but not larger than the picture.
pub fn fit((width, height): (u32, u32), max: (u32, u32)) -> (u32, u32) {
    let (w, h) = (u64::from(width.max(1)), u64::from(height.max(1)));
    let (max_w, max_h) = (u64::from(max.0), u64::from(max.1));
    if w <= max_w && h <= max_h {
        (w as u32, h as u32)
    } else if w * max_h > h * max_w {
        (max.0, (h * max_w / w).max(1) as u32)
    } else {
        ((w * max_h / h).max(1) as u32, max.1)
    }
}

/// For large parts: without enough memory the picture is missing, not the whole program.
pub fn reserve<T>(len: usize) -> Result<Vec<T>> {
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(len).map_err(|_| Error::TooLarge)?;
    Ok(buffer)
}

fn buffer<T: Clone + Default>(len: usize) -> Result<Vec<T>> {
    let mut buffer = reserve(len)?;
    buffer.resize(len, T::default());
    Ok(buffer)
}

fn check_size(width: usize, height: usize) -> Result<()> {
    match width.checked_mul(height) {
        Some(1..=MAX_PIXELS) => Ok(()),
        Some(0) => Err(Error::Broken),
        _ => Err(Error::TooLarge),
    }
}

fn decode_jpeg(data: &[u8], max: (u32, u32), unit: Option<&dyn JpegUnit>) -> Result<Pixels> {
    let start = Instant::now();
    let mut jpeg = Jpeg::new(data)?;
    check_size(jpeg.width, jpeg.height)?;
    let orientation = jpeg.orientation;
    let max = if orientation > 4 { (max.1, max.0) } else { max };
    let (width, height) = fit((jpeg.width as u32, jpeg.height as u32), max);

    let (full_width, full_height) = jpeg.padded_size();
    let fits = jpeg.is_simple() && 3 * full_width * full_height <= MAX_BUFFER;
    if let Some(unit) = unit.filter(|_| fits) {
        let mut shrink = Shrink::new((jpeg.width, jpeg.height), (width, height))?;
        let mut take = |rgb: &[u8]| {
            for line in rgb.chunks_exact(3 * full_width).take(jpeg.height) {
                shrink.line(&line[..3 * jpeg.width]);
            }
        };
        if unit.decode(data, full_width, full_height, &mut take) {
            return shrink.finish().and_then(|p| turn(p, orientation));
        }
    }

    let enough = |scale: &usize| {
        scaled_size(jpeg.width, *scale) >= width as usize
            && scaled_size(jpeg.height, *scale) >= height as usize
    };
    let scale = [1, 2, 4].into_iter().find(enough).unwrap_or(8);
    let size = (
        scaled_size(jpeg.width, scale),
        scaled_size(jpeg.height, scale),
    );
    let mut shrink = Shrink::new(size, (width, height))?;
    jpeg.decode(scale, &mut |line| {
        if start.elapsed() > MAX_TIME {
            return Err(Error::TooLarge);
        }
        if !line.is_empty() {
            shrink.line(line);
        }
        Ok(())
    })?;
    shrink.finish().and_then(|p| turn(p, orientation))
}

fn decode_png(data: &[u8], max: (u32, u32)) -> Result<Pixels> {
    let start = Instant::now();
    let limits = png::Limits { bytes: MAX_BUFFER };
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(data), limits);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    let failed = |e| match e {
        png::DecodingError::LimitsExceeded => Error::TooLarge,
        _ => Error::Broken,
    };
    let mut reader = decoder.read_info().map_err(failed)?;
    let (width, height) = reader.info().size();
    let size = (width as usize, height as usize);
    check_size(size.0, size.1)?;
    let channels = reader.output_color_type().0.samples();
    let mut shrink = Shrink::new(size, fit((width, height), max))?;
    let mut rgb = vec![0; 3 * size.0];
    let mut take = |line: &[u8]| {
        on_white(line, channels, &mut rgb);
        shrink.line(&rgb);
    };
    if reader.info().interlaced {
        let size = reader.output_buffer_size().ok_or(Error::TooLarge)?;
        if size > MAX_BUFFER {
            return Err(Error::TooLarge);
        }
        let mut all = buffer(size)?;
        let frame = reader.next_frame(&mut all).map_err(failed)?;
        all.chunks_exact(frame.line_size).for_each(take);
    } else {
        while let Some(row) = reader.next_row().map_err(failed)? {
            take(row.data());
            if start.elapsed() > MAX_TIME {
                return Err(Error::TooLarge);
            }
        }
    }
    shrink.finish()
}

fn decode_webp(data: &[u8], max: (u32, u32)) -> Result<Pixels> {
    let failed = |e| match e {
        image_webp::DecodingError::MemoryLimitExceeded => Error::TooLarge,
        _ => Error::Broken,
    };
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(data)).map_err(failed)?;
    decoder.set_memory_limit(MAX_WEBP);
    let (width, height) = decoder.dimensions();
    let size = (width as usize, height as usize);
    check_size(size.0, size.1)?;
    let channels = if decoder.has_alpha() { 4 } else { 3 };
    if size.0 * size.1 * (channels + 4) > MAX_WEBP {
        return Err(Error::TooLarge);
    }
    let mut all = buffer(size.0 * size.1 * channels)?;
    // The first picture of a moving one.
    decoder.read_image(&mut all).map_err(failed)?;
    let mut shrink = Shrink::new(size, fit((width, height), max))?;
    let mut rgb = vec![0; 3 * size.0];
    for line in all.chunks_exact(channels * size.0) {
        on_white(line, channels, &mut rgb);
        shrink.line(&rgb);
    }
    shrink.finish()
}

/// Turn a line of gray or RGB, with or without alpha, into RGB on white, like paper:
/// transparent drawings mostly have black lines.
fn on_white(line: &[u8], channels: usize, rgb: &mut [u8]) {
    for (to, from) in rgb.chunks_exact_mut(3).zip(line.chunks_exact(channels)) {
        let (color, alpha) = match *from {
            [y] => ([y; 3], 255),
            [y, a] => ([y; 3], a),
            [r, g, b] => ([r, g, b], 255),
            [r, g, b, a] => ([r, g, b], a),
            _ => return,
        };
        let alpha = u32::from(alpha);
        let mix = |c| ((u32::from(c) * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
        to.copy_from_slice(&color.map(mix));
    }
}

/// Long work sleeps for a moment once per second. FreeRTOS has a task of the least
/// importance on each core and complains when it never runs, which also makes gaps in the
/// sound of a call.
pub struct Breath(Instant);

impl Default for Breath {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Breath {
    pub fn take(&mut self) {
        if self.0.elapsed() > Duration::from_secs(1) {
            std::thread::sleep(Duration::from_millis(1));
            self.0 = Instant::now();
        }
    }
}

/// Makes a picture smaller, line by line. Each new pixel is the average of the area it
/// covers.
struct Shrink {
    from: (usize, usize),
    to: (usize, usize),
    /// One line in the new width, with 4 bits after the point.
    narrow: Vec<u32>,
    /// Sum of the lines for the next new one.
    sum: Vec<u32>,
    /// Height that is still missing for it. An old line is `to.1` high, a new one
    /// `from.1`.
    missing: usize,
    out: Vec<u16>,
    breath: Breath,
}

impl Shrink {
    fn new(from: (usize, usize), to: (u32, u32)) -> Result<Self> {
        let to = (to.0 as usize, to.1 as usize);
        Ok(Self {
            from,
            to,
            narrow: vec![0; 3 * to.0],
            sum: vec![0; 3 * to.0],
            missing: from.1,
            out: reserve(to.0 * to.1)?,
            breath: Breath::default(),
        })
    }

    fn line(&mut self, rgb: &[u8]) {
        self.breath.take();
        let (from, to) = (self.from.0, self.to.0);
        if from == to {
            for (to, from) in self.narrow.iter_mut().zip(rgb) {
                *to = u32::from(*from) << 4;
            }
        } else {
            let mut pixels = rgb.chunks_exact(3);
            // The old pixel, and how much of it is left; each is `to` wide.
            let (mut pixel, mut left) = ([0; 3], 0);
            for out in self.narrow.chunks_exact_mut(3) {
                let mut sum = [0; 3];
                let mut missing = from;
                while missing > 0 {
                    if left == 0 {
                        let Some(next) = pixels.next() else { break };
                        pixel = [next[0], next[1], next[2]].map(u32::from);
                        left = to;
                    }
                    let part = left.min(missing);
                    for (sum, value) in sum.iter_mut().zip(pixel) {
                        *sum += value * part as u32;
                    }
                    left -= part;
                    missing -= part;
                }
                out.copy_from_slice(&sum.map(|s| (s << 4) / from as u32));
            }
        }
        let mut left = self.to.1;
        while left > 0 && self.out.len() < self.to.0 * self.to.1 {
            let part = left.min(self.missing);
            for (sum, value) in self.sum.iter_mut().zip(&self.narrow) {
                *sum += value * part as u32;
            }
            left -= part;
            self.missing -= part;
            if self.missing == 0 {
                self.emit();
                self.missing = self.from.1;
            }
        }
    }

    fn emit(&mut self) {
        /// Hides the steps of the few colours of the screen.
        const DITHER: [[u32; 4]; 4] =
            [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
        let height = self.from.1 as u32;
        let pattern = DITHER[self.out.len() / self.to.0 % 4];
        for (x, sum) in self.sum.chunks_exact_mut(3).enumerate() {
            // 12 bits per colour. The pattern is worth one step of the result.
            let level = |sum: u32, bits: u32| {
                let step = 4080 / ((1 << bits) - 1);
                ((sum / height + pattern[x % 4] * step / 16) / step).min((1 << bits) - 1) as u16
            };
            let (r, g, b) = (level(sum[0], 5), level(sum[1], 6), level(sum[2], 5));
            self.out.push(r << 11 | g << 5 | b);
            sum.fill(0);
        }
    }

    fn finish(self) -> Result<Pixels> {
        if self.out.len() < self.to.0 * self.to.1 {
            return Err(Error::Broken);
        }
        Ok(Pixels {
            width: self.to.0 as u32,
            height: self.to.1 as u32,
            rgb565: self.out,
        })
    }
}

/// Turn a picture upright. The number is that of the EXIF data.
fn turn(pixels: Pixels, orientation: u8) -> Result<Pixels> {
    if orientation == 1 {
        return Ok(pixels);
    }
    let (w, h) = (pixels.width as usize, pixels.height as usize);
    let (width, height) = if orientation > 4 { (h, w) } else { (w, h) };
    let mut rgb565 = reserve(w * h)?;
    for y in 0..height {
        for x in 0..width {
            let (from_x, from_y) = match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                8 => (w - 1 - y, x),
                _ => (x, y),
            };
            rgb565.push(pixels.rgb565[from_y * w + from_x]);
        }
    }
    Ok(Pixels {
        width: width as u32,
        height: height as u32,
        rgb565,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_keep_their_proportions() {
        assert_eq!(fit((4000, 3000), (400, 300)), (400, 300));
        assert_eq!(fit((3000, 4000), (400, 300)), (225, 300));
        assert_eq!(fit((100, 50), (400, 300)), (100, 50));
        // Nonsense stays visible and inside.
        assert_eq!(fit((u32::MAX, 1), (400, 300)), (400, 1));
        assert_eq!(fit((0, 0), (400, 300)), (1, 1));
    }

    #[test]
    fn averages_cover_the_whole_picture() {
        // 3 pixels to 2: each new one has one and a half.
        let mut shrink = Shrink::new((3, 3), (2, 2)).unwrap();
        for _ in 0..3 {
            shrink.line(&[0, 0, 0, 255, 255, 255, 0, 0, 0]);
        }
        let gray = shrink.finish().unwrap().rgb565;
        for pixel in gray {
            // A third of white.
            assert!((9..=11).contains(&(pixel & 31)), "{pixel:#x}");
        }
    }

    #[test]
    fn pictures_are_turned_upright() {
        // a b c
        // d e f
        let pixels = || Pixels {
            width: 3,
            height: 2,
            rgb565: b"abcdef".map(u16::from).into(),
        };
        let expected = [
            (1, "abcdef"),
            (2, "cbafed"),
            (3, "fedcba"),
            (4, "defabc"),
            (5, "adbecf"),
            (6, "daebfc"),
            (7, "fcebda"),
            (8, "cfbead"),
        ];
        for (orientation, letters) in expected {
            let turned = turn(pixels(), orientation).unwrap();
            let found: Vec<u8> = turned.rgb565.iter().map(|p| *p as u8).collect();
            assert_eq!(String::from_utf8(found).unwrap(), letters, "{orientation}");
            assert_eq!(turned.width, if orientation > 4 { 2 } else { 3 });
        }
    }

    #[test]
    fn other_files_are_refused() {
        for data in [&b""[..], b"GIF89a", b"RIFF\0\0\0\0WAVE", b"<svg/>"] {
            assert_eq!(decode(data, (100, 100), None), Err(Error::Format));
        }
        assert_eq!(
            decode(b"RIFF\0\0\0\0WEBP", (9, 9), None),
            Err(Error::Broken)
        );
        assert_eq!(decode(&[0xFF, 0xD8], (9, 9), None), Err(Error::Broken));
        assert_eq!(
            decode(b"\x89PNG\r\n\x1a\n", (9, 9), None),
            Err(Error::Broken)
        );
    }
}
