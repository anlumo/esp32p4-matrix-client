//! Two computer voices for tests, as Opus packets of 20 ms from the original encoder.
//! tools/make_speech.py makes them.

use crate::codec::Decoder;

/// 14 seconds of a man, for the loudspeaker.
pub const FAR: &[u8] = include_bytes!("../speech/far.opus");
/// 11 seconds of a woman, for somebody in front of the display.
pub const NEAR: &[u8] = include_bytes!("../speech/near.opus");

pub fn packets(mut speech: &'static [u8]) -> impl Iterator<Item = &'static [u8]> {
    std::iter::from_fn(move || {
        let (length, rest) = speech.split_first_chunk()?;
        let (packet, rest) = rest.split_at_checked(u16::from_le_bytes(*length).into())?;
        speech = rest;
        Some(packet)
    })
}

/// All of it at 48 kHz.
pub fn samples(speech: &'static [u8]) -> Vec<i16> {
    let mut decoder = Decoder::default();
    let mut out = Vec::new();
    packets(speech).for_each(|packet| decoder.decode(packet, &mut out));
    out
}
