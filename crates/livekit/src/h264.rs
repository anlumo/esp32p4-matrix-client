//! What the encryption has to know about H.264. Servers and browsers look into the
//! packets, so the beginning of a frame stays readable, and the encrypted rest must not
//! look like something else (`naluUtils.ts` in client-sdk-js).

const START: [u8; 4] = [0, 0, 0, 1];

const SLICE: u8 = 1;
const KEY_SLICE: u8 = 5;
const SETTINGS: u8 = 7;
const DELIMITER: u8 = 9;

/// Bytes of a slice that stay readable.
const SLICE_START: usize = 2;

fn kind(unit: &[u8]) -> u8 {
    unit.first().map_or(0, |b| b & 0x1f)
}

/// Where the units begin and end, without the 00 00 01 or 00 00 00 01 between them.
fn units(frame: &[u8]) -> Vec<(usize, usize)> {
    let mut units: Vec<(usize, usize)> = Vec::new();
    let mut at = 0;
    while at + 3 <= frame.len() {
        if frame[at..at + 3] != START[1..] {
            at += 1;
            continue;
        }
        if let Some(last) = units.last_mut() {
            // Zeros at the end belong to the next start.
            let zeros = frame[last.0..at].iter().rev().take_while(|b| **b == 0);
            last.1 = at - zeros.count();
        }
        at += 3;
        units.push((at, frame.len()));
    }
    units
}

fn is_slice(unit: &[u8]) -> bool {
    matches!(kind(unit), SLICE | KEY_SLICE)
}

/// Whether the picture stands for itself and brings its settings.
pub(crate) fn is_key(frame: &[u8]) -> bool {
    let units = units(frame);
    let has = |what| {
        let mut units = units.iter();
        units.any(|(from, to)| kind(&frame[*from..*to]) == what)
    };
    has(SETTINGS) && has(KEY_SLICE)
}

/// How much of a frame is readable. `None` if there is no picture in it.
pub(crate) fn readable(frame: &[u8]) -> Option<usize> {
    let units = units(frame);
    let slice = units
        .iter()
        .find(|(from, to)| is_slice(&frame[*from..*to]))?;
    Some((slice.0 + SLICE_START).min(frame.len()))
}

/// Brings the readable part into the form in which it arrives, because the receiver
/// checks it together with the encrypted rest. Returns also how long it is.
pub(crate) fn prepare(frame: &[u8]) -> Option<(Vec<u8>, usize)> {
    // Room for what the encryption adds, too.
    let mut out = Vec::with_capacity(frame.len() + 64);
    for (from, to) in units(frame) {
        let unit = &frame[from..to];
        match kind(unit) {
            // It is not sent.
            DELIMITER => {}
            SETTINGS => {
                out.extend(START);
                out.extend(without_delay(unit).as_deref().unwrap_or(unit));
            }
            SLICE | KEY_SLICE => {
                out.extend(START);
                let readable = out.len() + SLICE_START.min(unit.len());
                // More slices can follow. They are encrypted as a whole.
                out.extend_from_slice(&frame[from..]);
                return Some((out, readable));
            }
            _ => {
                out.extend(START);
                out.extend_from_slice(unit);
            }
        }
    }
    None
}

/// Puts a 3 where the data would look like the start of a unit.
pub(crate) fn escape(data: &mut Vec<u8>, from: usize) {
    let mut zeros = 0;
    let mut at = from;
    while at < data.len() {
        if zeros >= 2 && data[at] <= 3 {
            // Rare enough in encrypted data to move the rest every time.
            data.insert(at, 3);
            zeros = 0;
            at += 1;
        }
        zeros = if data[at] == 0 { zeros + 1 } else { 0 };
        at += 1;
    }
}

pub(crate) fn unescape(data: &mut Vec<u8>, from: usize) {
    let mut zeros = 0;
    let mut to = from;
    for at in from..data.len() {
        let byte = data[at];
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        data[to] = byte;
        to += 1;
    }
    data.truncate(to);
}

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = self.data.get(self.at / 8)?;
        let bit = byte >> (7 - self.at % 8) & 1;
        self.at += 1;
        Some(bit.into())
    }

    fn bits(&mut self, count: u32) -> Option<u32> {
        (0..count).try_fold(0, |value, _| Some(value << 1 | self.bit()?))
    }

    /// A number with as many zeros in front as it has more digits.
    fn number(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
        }
        if zeros > 31 {
            return None;
        }
        Some((1 << zeros | self.bits(zeros)?) - 1)
    }
}

#[derive(Default)]
struct Writer {
    data: Vec<u8>,
    at: usize,
}

impl Writer {
    fn bits(&mut self, value: u32, count: u32) {
        for i in (0..count).rev() {
            if self.at.is_multiple_of(8) {
                self.data.push(0);
            }
            *self.data.last_mut().expect("just added") |=
                ((value >> i & 1) as u8) << (7 - self.at % 8);
            self.at += 1;
        }
    }

    fn number(&mut self, value: u32) {
        let digits = 32 - (value + 1).leading_zeros();
        self.bits(0, digits - 1);
        self.bits(value + 1, digits);
    }
}

/// The settings of a video (SPS) with the promise that pictures come in the order in
/// which they are shown. Chrome puts it in while receiving if it is missing, before
/// the decryption, and then the check of the readable part fails (`SpsVuiRewriter` in
/// WebRTC). `None` if the promise is there, or the settings are none that we know.
fn without_delay(unit: &[u8]) -> Option<Vec<u8>> {
    let mut data = unit.to_vec();
    unescape(&mut data, 0);
    let mut bits = Bits { data: &data, at: 8 };
    let profile = bits.bits(8)?;
    if !matches!(profile, 66 | 77 | 88) {
        return None;
    }
    bits.bits(16)?;
    bits.number()?;
    // Numbers of frames, and three ways to number the order of the pictures.
    bits.number()?;
    match bits.number()? {
        0 => {
            bits.number()?;
        }
        1 => {
            bits.bit()?;
            bits.number()?;
            bits.number()?;
            for _ in 0..bits.number()? {
                bits.number()?;
            }
        }
        _ => {}
    }
    let references = bits.number()?;
    bits.bit()?;
    bits.number()?;
    bits.number()?;
    if bits.bit()? == 0 {
        bits.bit()?;
    }
    bits.bit()?;
    if bits.bit()? == 1 {
        for _ in 0..4 {
            bits.number()?;
        }
    }
    let end = bits.at;
    if bits.bit()? == 1 && promises_order(&mut bits)? <= references {
        return None;
    }

    let mut out = Writer::default();
    let mut old = Bits { data: &data, at: 0 };
    for _ in 0..end {
        out.bits(old.bit()?, 1);
    }
    // There is more, but nothing about shape, colours and time.
    out.bits(1, 1);
    out.bits(0, 8);
    out.bits(1, 1);
    // The same values as Chrome, or it would change them again.
    out.bits(1, 1);
    for value in [2, 1, 16, 16, 0, references] {
        out.number(value);
    }
    // The end.
    out.bits(1, 1);
    let mut data = out.data;
    escape(&mut data, 1);
    Some(data)
}

/// Reads the additional information. Returns for how many pictures a decoder has to
/// wait, or a large number if it is not said.
fn promises_order(bits: &mut Bits) -> Option<u32> {
    // The shape of a pixel.
    if bits.bit()? == 1 && bits.bits(8)? == 255 {
        bits.bits(32)?;
    }
    if bits.bit()? == 1 {
        bits.bit()?;
    }
    if bits.bit()? == 1 {
        bits.bits(4)?;
        if bits.bit()? == 1 {
            bits.bits(24)?;
        }
    }
    if bits.bit()? == 1 {
        bits.number()?;
        bits.number()?;
    }
    if bits.bit()? == 1 {
        bits.bits(32)?;
        bits.bits(32)?;
        bits.bit()?;
    }
    let mut buffers = false;
    for _ in 0..2 {
        if bits.bit()? == 1 {
            buffers = true;
            let count = bits.number()? + 1;
            bits.bits(8)?;
            for _ in 0..count {
                bits.number()?;
                bits.number()?;
                bits.bit()?;
            }
            bits.bits(20)?;
        }
    }
    if buffers {
        bits.bit()?;
    }
    bits.bit()?;
    if bits.bit()? == 0 {
        return Some(u32::MAX);
    }
    bits.bit()?;
    for _ in 0..4 {
        bits.number()?;
    }
    let (reordered, waiting) = (bits.number()?, bits.number()?);
    Some(if reordered == 0 { waiting } else { u32::MAX })
}

/// The number of the settings (PPS) that the first slice of a frame uses. Browsers read
/// it before the decryption and throw the frame away if they do not know them.
pub(crate) fn settings_used(slice: &[u8]) -> Option<u32> {
    if kind(slice) != KEY_SLICE {
        return None;
    }
    let mut data = slice[1..slice.len().min(17)].to_vec();
    unescape(&mut data, 0);
    let mut bits = Bits { data: &data, at: 0 };
    bits.number()?;
    bits.number()?;
    bits.number()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Settings for 128x96 without the promise, from a hardware encoder.
    const SPS: [u8; 7] = [0x67, 0x42, 0x00, 0x0a, 0xf8, 0x41, 0xa2];
    const PPS: [u8; 4] = [0x68, 0xce, 0x38, 0x80];

    pub(crate) fn frame(slice: &[u8]) -> Vec<u8> {
        let mut frame = vec![0, 0, 0, 1, DELIMITER, 0xf0];
        for unit in [&SPS[..], &PPS, slice] {
            frame.extend([0, 0, 1]);
            frame.extend(unit);
        }
        frame
    }

    #[test]
    fn units_of_a_frame() {
        let data = [0, 0, 0, 1, 9, 9, 0, 0, 0, 1, 7, 0, 0, 1, 5, 0];
        assert_eq!(units(&data), [(4, 6), (10, 11), (14, 16)]);
        assert_eq!(readable(&data), Some(16));
        assert_eq!(readable(&data[..12]), None);
        assert!(units(&[0, 0]).is_empty());
    }

    #[test]
    fn a_frame_as_it_arrives() {
        let (data, readable) = prepare(&frame(&[0x65, 0x88, 1, 2, 0, 0, 1, 0x41, 7])).unwrap();
        // The slice is the third one, and the rest is untouched.
        assert_eq!(units(&data).len(), 4);
        assert_eq!(
            data[readable - 6..],
            [0, 0, 0, 1, 0x65, 0x88, 1, 2, 0, 0, 1, 0x41, 7]
        );
        assert_eq!(super::readable(&data), Some(readable));
        // What arrives is not changed once more.
        assert_eq!(prepare(&data).unwrap(), (data, readable));
        assert!(prepare(&frame(&[6, 1])).is_none());
    }

    #[test]
    fn the_promise_is_added_once() {
        let with = without_delay(&SPS).unwrap();
        assert_eq!(with[..5], SPS[..5]);
        assert!(with.len() > SPS.len());
        assert_eq!(without_delay(&with), None);
        // x264 with `-tune zerolatency` has it.
        let x264 = [
            0x67, 0x42, 0xc0, 0x0d, 0xda, 0x05, 0x07, 0xec, 0x04, 0x40, 0x00, 0x00, 0x03, 0x00,
            0x40, 0x00, 0x00, 0x07, 0x83, 0xc5, 0x0a, 0xa8,
        ];
        assert_eq!(without_delay(&x264), None);
        for length in 0..SPS.len() {
            assert_eq!(without_delay(&SPS[..length]), None);
        }
    }

    #[test]
    fn escaping() {
        for (plain, escaped) in [
            (&[1, 0, 0, 1][..], &[1, 0, 0, 3, 1][..]),
            (&[0, 0, 0, 0, 0], &[0, 0, 3, 0, 0, 3, 0]),
            (&[0, 0, 3], &[0, 0, 3, 3]),
            (&[0, 0, 4, 0, 1], &[0, 0, 4, 0, 1]),
        ] {
            let mut data = plain.to_vec();
            escape(&mut data, 0);
            assert_eq!(data, escaped);
            unescape(&mut data, 0);
            assert_eq!(data, plain);
        }
    }

    #[test]
    fn numbers() {
        let mut out = Writer::default();
        let values = [0, 1, 2, 7, 16, 255, 70_000];
        values.iter().for_each(|v| out.number(*v));
        let mut bits = Bits {
            data: &out.data,
            at: 0,
        };
        values
            .iter()
            .for_each(|v| assert_eq!(bits.number(), Some(*v)));
        assert_eq!(
            Bits {
                data: &[0; 9],
                at: 0
            }
            .number(),
            None
        );
        // first_mb 0, slice_type 7, settings 0: 1 0001000 1
        assert_eq!(settings_used(&[0x65, 0x88, 0x80]), Some(0));
        assert_eq!(settings_used(&[0x41, 0x88, 0x80]), None);
    }
}
