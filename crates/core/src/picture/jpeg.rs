//! JPEG, baseline and progressive.
//!
//! Reduces the picture by 2, 4 or 8 while decoding and hands out one line after the
//! other, so that a photo with 12 megapixels needs little memory. Other decoders in
//! Rust need all of it at once or start threads of their own.

use super::{Error, Result};

/// Coefficients of progressive pictures have to be in memory all at once, with two bytes
/// each. Enough for 4 megapixels of the usual kind.
const MAX_COEFFICIENTS: usize = 6 << 20;
const FAST_BITS: usize = 9;

const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

struct Huffman {
    /// By the next bits: length and symbol; length 0 for longer codes.
    fast: Vec<(u8, u8)>,
    /// Per length: first code after the last one, left-aligned to 16 bits.
    limit: [u32; 17],
    /// Per length: what to add to a code to get the index of its symbol.
    delta: [i32; 17],
    symbols: Vec<u8>,
}

impl Huffman {
    fn new(counts: &[u8], symbols: &[u8]) -> Result<Self> {
        let mut table = Self {
            fast: vec![(0, 0); 1 << FAST_BITS],
            limit: [0; 17],
            delta: [0; 17],
            symbols: symbols.into(),
        };
        let (mut code, mut index) = (0_u32, 0);
        for len in 1..=16 {
            let count = usize::from(counts[len - 1]);
            table.delta[len] = index as i32 - code as i32;
            for &symbol in &symbols[index..index + count] {
                if code >= 1 << len {
                    return Err(Error::Broken);
                }
                if len <= FAST_BITS {
                    let first = (code as usize) << (FAST_BITS - len);
                    let same = 1 << (FAST_BITS - len);
                    table.fast[first..first + same].fill((len as u8, symbol));
                }
                code += 1;
            }
            index += count;
            table.limit[len] = code << (16 - len);
            code <<= 1;
        }
        Ok(table)
    }
}

/// The compressed bits. After the end of a scan come zeros.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    buffer: u32,
    count: u32,
}

impl Bits<'_> {
    fn fill(&mut self) {
        while self.count <= 24 {
            let byte = match self.data.get(self.at) {
                Some(0xFF) if self.data.get(self.at + 1) == Some(&0) => {
                    self.at += 2;
                    0xFF
                }
                Some(0xFF) | None => 0,
                Some(&byte) => {
                    self.at += 1;
                    byte
                }
            };
            self.buffer |= u32::from(byte) << (24 - self.count);
            self.count += 8;
        }
    }

    /// Up to 16 bits.
    fn take(&mut self, count: u32) -> u32 {
        if count == 0 {
            return 0;
        }
        if self.count < count {
            self.fill();
        }
        let bits = self.buffer >> (32 - count);
        self.buffer <<= count;
        self.count -= count;
        bits
    }

    fn symbol(&mut self, table: &Huffman) -> Result<u8> {
        if self.count < 16 {
            self.fill();
        }
        let (len, symbol) = table.fast[(self.buffer >> (32 - FAST_BITS)) as usize];
        if len > 0 {
            self.take(len.into());
            return Ok(symbol);
        }
        let next = self.buffer >> 16;
        let len = (FAST_BITS + 1..=16).find(|&len| next < table.limit[len]);
        let len = len.ok_or(Error::Broken)?;
        let code = self.take(len as u32) as i32;
        let symbol = table.symbols.get((code + table.delta[len]) as usize);
        symbol.copied().ok_or(Error::Broken)
    }

    /// A number of so many bits, as JPEG writes them.
    fn number(&mut self, bits: u8) -> Result<i32> {
        if bits > 15 {
            return Err(Error::Broken);
        }
        let value = self.take(bits.into()) as i32;
        let negative = bits > 0 && value < 1 << (bits - 1);
        Ok(if negative {
            value - (1 << bits) + 1
        } else {
            value
        })
    }

    /// Forget the rest of the byte and go on after the next restart marker.
    fn restart(&mut self) {
        (self.buffer, self.count) = (0, 0);
        while let Some(rest) = self.data.get(self.at..self.at + 2) {
            match rest {
                [0xFF, 0xD0..=0xD7] => {
                    self.at += 2;
                    return;
                }
                [0xFF, 0 | 0xFF] => self.at += 1,
                // The next part of the file.
                [0xFF, _] => return,
                _ => self.at += 1,
            }
        }
    }
}

#[derive(Clone, Default)]
struct Component {
    id: u8,
    h: usize,
    v: usize,
    quantization: usize,
    /// Blocks per line and column, with those that only fill up the last MCU.
    blocks: (usize, usize),
    /// Blocks that belong to the picture.
    used: (usize, usize),
    prediction: i32,
    dc: usize,
    ac: usize,
    coefficients: Vec<i16>,
}

/// What a scan contains.
struct Scan {
    components: Vec<usize>,
    from: usize,
    to: usize,
    high: u8,
    low: u8,
}

pub struct Jpeg<'a> {
    data: &'a [u8],
    at: usize,
    pub width: usize,
    pub height: usize,
    progressive: bool,
    /// As in the EXIF data: 1 is upright, from 5 on width and height are swapped.
    pub orientation: u8,
    /// The colours are RGB instead of YCbCr.
    rgb: bool,
    quantization: [[u16; 64]; 4],
    dc: [Option<Huffman>; 4],
    ac: [Option<Huffman>; 4],
    restart: usize,
    components: Vec<Component>,
    /// The scan that comes next.
    scan: Option<Scan>,
}

fn word(data: &[u8], at: usize) -> Result<usize> {
    let bytes = data.get(at..at + 2).ok_or(Error::Broken)?;
    Ok(usize::from(bytes[0]) << 8 | usize::from(bytes[1]))
}

impl<'a> Jpeg<'a> {
    /// Read everything in front of the first scan.
    pub fn new(data: &'a [u8]) -> Result<Self> {
        let mut jpeg = Self {
            data,
            at: 2,
            width: 0,
            height: 0,
            progressive: false,
            orientation: 1,
            rgb: false,
            quantization: [[1; 64]; 4],
            dc: Default::default(),
            ac: Default::default(),
            restart: 0,
            components: Vec::new(),
            scan: None,
        };
        jpeg.scan = jpeg.next_scan()?;
        if jpeg.scan.is_none() {
            return Err(Error::Broken);
        }
        Ok(jpeg)
    }

    /// Whether the decoder in the chip can read it.
    pub fn is_simple(&self) -> bool {
        !self.progressive && self.is_streamed()
    }

    /// Size of a whole number of MCUs.
    pub fn padded_size(&self) -> (usize, usize) {
        let (h, v) = self.sampling();
        (
            self.width.next_multiple_of(8 * h),
            self.height.next_multiple_of(8 * v),
        )
    }

    fn sampling(&self) -> (usize, usize) {
        let h = self.components.iter().map(|c| c.h).max();
        let v = self.components.iter().map(|c| c.v).max();
        (h.unwrap_or(1), v.unwrap_or(1))
    }

    /// Everything is in one scan.
    fn is_streamed(&self) -> bool {
        let scan = self.scan.as_ref();
        !self.progressive && scan.is_some_and(|s| s.components.len() == self.components.len())
    }

    /// Read the parts up to the next scan. `None` at the end.
    fn next_scan(&mut self) -> Result<Option<Scan>> {
        loop {
            // Leftovers of the last scan and fill bytes.
            while let Some(rest) = self.data.get(self.at..self.at + 2) {
                if rest[0] == 0xFF && !matches!(rest[1], 0 | 0xFF | 0xD0..=0xD7) {
                    break;
                }
                self.at += 1;
            }
            let Some(rest) = self.data.get(self.at..self.at + 2) else {
                return Ok(None);
            };
            let marker = rest[1];
            if marker == 0xD9 {
                return Ok(None);
            }
            let len = word(self.data, self.at + 2)?;
            let part = self.data.get(self.at + 4..self.at + 2 + len);
            let part = part.ok_or(Error::Broken)?;
            self.at += 2 + len;
            match marker {
                0xDB => self.read_quantization(part)?,
                0xC4 => self.read_huffman(part)?,
                0xDD => self.restart = word(part, 0)?,
                0xE1 => self.orientation = orientation(part).unwrap_or(self.orientation),
                0xEE if part.starts_with(b"Adobe") => self.rgb = part.get(11) == Some(&0),
                0xC0..=0xC2 => self.read_frame(part, marker == 0xC2)?,
                // Lossless, hierarchical, arithmetic: nobody uses them.
                0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return Err(Error::Format),
                0xDA => return self.read_scan(part).map(Some),
                _ => {}
            }
        }
    }

    fn read_quantization(&mut self, mut part: &[u8]) -> Result<()> {
        while let Some((&kind, rest)) = part.split_first() {
            let table = self.quantization.get_mut(usize::from(kind & 15));
            let table = table.ok_or(Error::Broken)?;
            let size = if kind >> 4 == 0 { 64 } else { 128 };
            let (values, rest) = rest.split_at_checked(size).ok_or(Error::Broken)?;
            for (i, at) in ZIGZAG.iter().enumerate() {
                table[usize::from(*at)] = if size == 64 {
                    values[i].into()
                } else {
                    word(values, 2 * i)? as u16
                };
            }
            part = rest;
        }
        Ok(())
    }

    fn read_huffman(&mut self, mut part: &[u8]) -> Result<()> {
        while let Some((&kind, rest)) = part.split_first() {
            let (counts, rest) = rest.split_at_checked(16).ok_or(Error::Broken)?;
            let count = counts.iter().map(|c| usize::from(*c)).sum();
            let (symbols, rest) = rest.split_at_checked(count).ok_or(Error::Broken)?;
            let tables = match kind >> 4 {
                0 => &mut self.dc,
                1 => &mut self.ac,
                _ => return Err(Error::Broken),
            };
            let table = tables.get_mut(usize::from(kind & 15));
            *table.ok_or(Error::Broken)? = Some(Huffman::new(counts, symbols)?);
            part = rest;
        }
        Ok(())
    }

    fn read_frame(&mut self, part: &[u8], progressive: bool) -> Result<()> {
        if !self.components.is_empty() || part.len() < 6 {
            return Err(Error::Broken);
        }
        if part[0] != 8 {
            return Err(Error::Format);
        }
        self.progressive = progressive;
        (self.height, self.width) = (word(part, 1)?, word(part, 3)?);
        let count = usize::from(part[5]);
        // Four are for printing.
        if !matches!(count, 1 | 3) {
            return Err(Error::Format);
        }
        if self.width == 0 || self.height == 0 || part.len() < 6 + 3 * count {
            return Err(Error::Broken);
        }
        let mut components = Vec::new();
        for entry in part[6..6 + 3 * count].chunks(3) {
            let component = Component {
                id: entry[0],
                h: (entry[1] >> 4).into(),
                v: (entry[1] & 15).into(),
                quantization: entry[2].into(),
                ..Default::default()
            };
            let sampling = 1..=4;
            if !sampling.contains(&component.h)
                || !sampling.contains(&component.v)
                || component.quantization > 3
            {
                return Err(Error::Broken);
            }
            components.push(component);
        }
        if count == 1 {
            // Has no meaning for one colour.
            (components[0].h, components[0].v) = (1, 1);
        } else if components.iter().map(|c| c.id).eq(*b"RGB") {
            self.rgb = true;
        }
        self.components = components;
        let (h, v) = self.sampling();
        let mcus = (self.width.div_ceil(8 * h), self.height.div_ceil(8 * v));
        for c in &mut self.components {
            c.blocks = (mcus.0 * c.h, mcus.1 * c.v);
            c.used = (
                (self.width * c.h).div_ceil(8 * h),
                (self.height * c.v).div_ceil(8 * v),
            );
        }
        Ok(())
    }

    fn read_scan(&mut self, part: &[u8]) -> Result<Scan> {
        let count = usize::from(*part.first().ok_or(Error::Broken)?);
        if count == 0 || count > self.components.len() || part.len() < 4 + 2 * count {
            return Err(Error::Broken);
        }
        let mut components = Vec::new();
        for entry in part[1..1 + 2 * count].chunks(2) {
            let at = self.components.iter().position(|c| c.id == entry[0]);
            let at = at.filter(|at| !components.contains(at));
            let at = at.ok_or(Error::Broken)?;
            let component = &mut self.components[at];
            component.dc = (entry[1] >> 4 & 3).into();
            component.ac = (entry[1] & 3).into();
            components.push(at);
        }
        let last = &part[1 + 2 * count..];
        let mut scan = Scan {
            components,
            from: last[0].into(),
            to: last[1].into(),
            high: last[2] >> 4,
            low: last[2] & 15,
        };
        if !self.progressive {
            (scan.from, scan.to, scan.high, scan.low) = (0, 63, 0, 0);
        } else if scan.from > scan.to
            || scan.to > 63
            || scan.low > 13
            || (scan.from == 0) != (scan.to == 0)
            || scan.from > 0 && count > 1
        {
            return Err(Error::Broken);
        }
        Ok(scan)
    }

    /// Decode with `scale` of 8 pixels per direction (8, 4, 2 or 1). `line` gets the
    /// lines from the top, as RGB; the size is [`scaled_size`]. It can stop the work.
    pub fn decode(
        &mut self,
        scale: usize,
        line: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut painter = Painter::new(self, scale);
        if self.is_streamed() {
            return self.decode_stream(&mut painter, line);
        }
        let size = |c: &Component| c.blocks.0 * c.blocks.1 * 64;
        if self.components.iter().map(size).sum::<usize>() > MAX_COEFFICIENTS {
            return Err(Error::TooLarge);
        }
        for c in &mut self.components {
            c.coefficients = super::buffer(size(c))?;
        }
        // Until the first line there is nothing to show, but the caller has to be able
        // to stop: a small file can have thousands of scans.
        while let Some(scan) = self.scan.take() {
            self.decode_scan(&scan, line)?;
            self.scan = self.next_scan()?;
        }
        let mcu_rows = self.components[0].blocks.1 / self.components[0].v;
        for row in 0..mcu_rows {
            for (i, c) in self.components.iter().enumerate() {
                for y in 0..c.v {
                    for x in 0..c.blocks.0 {
                        let at = ((row * c.v + y) * c.blocks.0 + x) * 64;
                        let block = c.coefficients[at..at + 64].try_into().unwrap();
                        painter.block(i, x, y, block, &self.quantization[c.quantization]);
                    }
                }
            }
            painter.lines(line)?;
        }
        Ok(())
    }

    fn decode_stream(
        &mut self,
        painter: &mut Painter,
        line: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut bits = self.bits();
        let (columns, rows) = (
            self.components[0].blocks.0 / self.components[0].h,
            self.components[0].blocks.1 / self.components[0].v,
        );
        let mut until_restart = self.restart;
        for _ in 0..rows {
            for column in 0..columns {
                if self.restart > 0 {
                    if until_restart == 0 {
                        bits.restart();
                        self.components.iter_mut().for_each(|c| c.prediction = 0);
                        until_restart = self.restart;
                    }
                    until_restart -= 1;
                }
                for (i, c) in self.components.iter_mut().enumerate() {
                    let dc = self.dc[c.dc].as_ref().ok_or(Error::Broken)?;
                    let ac = self.ac[c.ac].as_ref().ok_or(Error::Broken)?;
                    for y in 0..c.v {
                        for x in 0..c.h {
                            let mut block = [0; 64];
                            read_dc(&mut bits, dc, &mut c.prediction, &mut block, 0)?;
                            read_block(&mut bits, ac, &mut block)?;
                            let table = &self.quantization[c.quantization];
                            painter.block(i, column * c.h + x, y, &block, table);
                        }
                    }
                }
            }
            painter.lines(line)?;
        }
        Ok(())
    }

    fn bits(&self) -> Bits<'a> {
        Bits {
            data: self.data,
            at: self.at,
            buffer: 0,
            count: 0,
        }
    }

    /// Take the coefficients of a scan in.
    fn decode_scan(
        &mut self,
        scan: &Scan,
        line: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut bits = self.bits();
        for c in &mut self.components {
            c.prediction = 0;
        }
        // One colour alone leaves out the blocks that only fill up the MCU.
        let alone = scan.components.len() == 1;
        let first = &self.components[scan.components[0]];
        let (columns, rows) = if alone {
            first.used
        } else {
            (first.blocks.0 / first.h, first.blocks.1 / first.v)
        };
        let mut until_restart = self.restart;
        let mut end_of_band = 0;
        for row in 0..rows {
            line(&[])?;
            for column in 0..columns {
                if self.restart > 0 {
                    if until_restart == 0 {
                        bits.restart();
                        self.components.iter_mut().for_each(|c| c.prediction = 0);
                        end_of_band = 0;
                        until_restart = self.restart;
                    }
                    until_restart -= 1;
                }
                for &i in &scan.components {
                    let c = &mut self.components[i];
                    let (h, v) = if alone { (1, 1) } else { (c.h, c.v) };
                    for y in 0..v {
                        for x in 0..h {
                            let at = ((row * v + y) * c.blocks.0 + column * h + x) * 64;
                            let block = &mut c.coefficients[at..at + 64];
                            let block: &mut [i16; 64] = block.try_into().unwrap();
                            let dc = self.dc[c.dc].as_ref().ok_or(Error::Broken);
                            let ac = self.ac[c.ac].as_ref().ok_or(Error::Broken);
                            if !self.progressive {
                                read_dc(&mut bits, dc?, &mut c.prediction, block, 0)?;
                                read_block(&mut bits, ac?, block)?;
                            } else if scan.from > 0 {
                                read_band(&mut bits, ac?, scan, block, &mut end_of_band)?;
                            } else if scan.high == 0 {
                                read_dc(&mut bits, dc?, &mut c.prediction, block, scan.low)?;
                            } else if bits.take(1) == 1 {
                                block[0] |= 1 << scan.low;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// Width or height after decoding with this scale.
pub fn scaled_size(size: usize, scale: usize) -> usize {
    (size * scale).div_ceil(8)
}

fn read_dc(
    bits: &mut Bits,
    table: &Huffman,
    prediction: &mut i32,
    block: &mut [i16; 64],
    low: u8,
) -> Result<()> {
    let len = bits.symbol(table)?;
    // A stranger can make it grow without end.
    *prediction = (*prediction + bits.number(len)?).clamp(-32768, 32767);
    block[0] = (*prediction << low) as i16;
    Ok(())
}

/// The other coefficients of a baseline block.
fn read_block(bits: &mut Bits, table: &Huffman, block: &mut [i16; 64]) -> Result<()> {
    let mut at = 1;
    while at < 64 {
        let symbol = bits.symbol(table)?;
        let (zeros, len) = (usize::from(symbol >> 4), symbol & 15);
        if len == 0 {
            if zeros < 15 {
                break;
            }
            at += 16;
            continue;
        }
        at += zeros;
        let value = bits.number(len)?;
        let position = ZIGZAG.get(at).ok_or(Error::Broken)?;
        block[usize::from(*position)] = value as i16;
        at += 1;
    }
    Ok(())
}

/// Some coefficients of a progressive block, or one more bit of them.
fn read_band(
    bits: &mut Bits,
    table: &Huffman,
    scan: &Scan,
    block: &mut [i16; 64],
    end_of_band: &mut u32,
) -> Result<()> {
    let refines = scan.high > 0;
    let bit = 1_i16 << scan.low;
    let mut at = scan.from;
    while at <= scan.to && *end_of_band == 0 {
        let symbol = bits.symbol(table)?;
        let (mut zeros, len) = (u32::from(symbol >> 4), symbol & 15);
        let mut value = 0;
        if len == 0 {
            if zeros < 15 {
                *end_of_band = (1 << zeros) + bits.take(zeros);
                break;
            }
            // 16 zeros, the last one takes the place of the value.
        } else if refines {
            value = if bits.take(1) == 1 { bit } else { -bit };
        } else {
            value = (bits.number(len)? << scan.low) as i16;
        }
        if !refines {
            at += zeros as usize;
            zeros = 0;
        }
        loop {
            if at > scan.to {
                break;
            }
            let place = &mut block[usize::from(ZIGZAG[at])];
            at += 1;
            if refines && *place != 0 {
                refine(bits, place, bit);
            } else if zeros == 0 {
                *place = value;
                break;
            } else {
                zeros -= 1;
            }
        }
    }
    if *end_of_band > 0 {
        *end_of_band -= 1;
        if refines {
            for position in ZIGZAG.iter().take(scan.to + 1).skip(at) {
                let place = &mut block[usize::from(*position)];
                if *place != 0 {
                    refine(bits, place, bit);
                }
            }
        }
    }
    Ok(())
}

fn refine(bits: &mut Bits, place: &mut i16, bit: i16) {
    if bits.take(1) == 1 && *place & bit == 0 {
        *place = place.saturating_add(if *place > 0 { bit } else { -bit });
    }
}

/// Turns the coefficients of one line of MCUs into lines of pixels.
struct Painter {
    scale: usize,
    /// Per pixel and frequency, with 12 bits after the point.
    wave: [[i32; 8]; 8],
    planes: Vec<Plane>,
    /// Lines that are still missing.
    left: usize,
    mcu_height: usize,
    rgb: bool,
    out: Vec<u8>,
}

struct Plane {
    data: Vec<u8>,
    stride: usize,
    /// How often a value counts, to the right and down, as a fraction.
    h: (usize, usize),
    v: (usize, usize),
}

impl Painter {
    fn new(jpeg: &Jpeg, scale: usize) -> Self {
        let (h, v) = jpeg.sampling();
        let plane = |c: &Component| Plane {
            data: vec![0; c.blocks.0 * scale * c.v * scale],
            stride: c.blocks.0 * scale,
            h: (c.h, h),
            v: (c.v, v),
        };
        let mut wave = [[0; 8]; 8];
        for (x, line) in wave.iter_mut().enumerate().take(scale) {
            for (k, value) in line.iter_mut().enumerate().take(scale) {
                let angle = ((2 * x + 1) * k) as f32 * std::f32::consts::PI / (2 * scale) as f32;
                let size = if k == 0 { 0.125_f32.sqrt() } else { 0.5 };
                *value = (size * angle.cos() * 4096.0).round() as i32;
            }
        }
        Self {
            scale,
            wave,
            planes: jpeg.components.iter().map(plane).collect(),
            left: scaled_size(jpeg.height, scale),
            mcu_height: v * scale,
            rgb: jpeg.rgb,
            out: vec![0; 3 * scaled_size(jpeg.width, scale)],
        }
    }

    /// Paint one block: the inverse cosine transform, with only as many frequencies
    /// as the smaller picture can show.
    fn block(&mut self, plane: usize, x: usize, y: usize, block: &[i16; 64], table: &[u16; 64]) {
        let n = self.scale;
        let plane = &mut self.planes[plane];
        let start = y * n * plane.stride + x * n;
        // No real picture has more, and more does not fit into 32 bits.
        let value = |i: usize| (i32::from(block[i]) * i32::from(table[i])).clamp(-2047, 2047);
        let flat = (0..n).all(|k| {
            let line = &block[8 * k..8 * k + n];
            line.iter().skip(usize::from(k == 0)).all(|c| *c == 0)
        });
        if flat {
            let level = ((value(0) + 4 >> 3) + 128).clamp(0, 255) as u8;
            for line in 0..n {
                let at = start + line * plane.stride;
                plane.data[at..at + n].fill(level);
            }
            return;
        }
        let mut half = [[0; 8]; 8];
        for k in 0..n {
            let line: [i32; 8] = std::array::from_fn(|i| if i < n { value(8 * k + i) } else { 0 });
            if line == [0; 8] {
                continue;
            }
            for (to, wave) in half[k].iter_mut().zip(&self.wave[..n]) {
                let sum: i32 = line.iter().zip(wave).map(|(a, b)| a * b).sum();
                *to = sum + 256 >> 9;
            }
        }
        for (line, wave) in self.wave[..n].iter().enumerate() {
            let at = start + line * plane.stride;
            for (x, to) in plane.data[at..at + n].iter_mut().enumerate() {
                let sum: i32 = half[..n].iter().zip(wave).map(|(a, b)| a[x] * b).sum();
                *to = ((sum + (1 << 14) >> 15) + 128).clamp(0, 255) as u8;
            }
        }
    }

    /// Hand out the lines of the MCUs that were painted.
    fn lines(&mut self, line: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
        let count = self.mcu_height.min(self.left);
        self.left -= count;
        for y in 0..count {
            let of = |plane: &Plane, x: usize| {
                let (x, y) = (x * plane.h.0 / plane.h.1, y * plane.v.0 / plane.v.1);
                i32::from(plane.data[y * plane.stride + x])
            };
            for (x, to) in self.out.chunks_exact_mut(3).enumerate() {
                let first = of(&self.planes[0], x);
                if self.planes.len() == 1 {
                    to.fill(first as u8);
                    continue;
                }
                let (second, third) = (of(&self.planes[1], x), of(&self.planes[2], x));
                let rgb = if self.rgb {
                    [first, second, third]
                } else {
                    let (cb, cr) = (second - 128, third - 128);
                    [
                        first + (91881 * cr + 32768 >> 16),
                        first - (22554 * cb + 46802 * cr + 32768 >> 16),
                        first + (116130 * cb + 32768 >> 16),
                    ]
                };
                to.copy_from_slice(&rgb.map(|c| c.clamp(0, 255) as u8));
            }
            line(&self.out)?;
        }
        Ok(())
    }
}

/// How the camera was held, from the EXIF data.
fn orientation(part: &[u8]) -> Option<u8> {
    let tiff = part.strip_prefix(b"Exif\0\0")?;
    let little = tiff.starts_with(b"II");
    let number = |at: usize, len: usize| {
        let bytes = tiff.get(at..at.checked_add(len)?)?.iter();
        let add = |sum: usize, byte: &u8| sum << 8 | usize::from(*byte);
        Some(if little {
            bytes.rev().fold(0, add)
        } else {
            bytes.fold(0, add)
        })
    };
    let start = number(4, 4)?;
    for i in 0..number(start, 2)? {
        let entry = start.checked_add(2 + 12 * i)?;
        if number(entry, 2)? == 0x112 {
            let value = number(entry + 8, 2)?;
            return (1..=8).contains(&value).then_some(value as u8);
        }
    }
    None
}
