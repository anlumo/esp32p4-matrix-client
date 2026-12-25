//! Opus, set up for a call.

use ropus::{Application, Bitrate, Channels, DecodeMode, InbandFec, Signal};

use crate::{PACKET, RATE, VOICE_RATE, VOICE_STEP};

/// The longest that one packet can hold, 120 ms.
pub const LONGEST: usize = 6 * PACKET;

// In boxes, because they are too large to be moved around on a small stack.
pub struct Encoder(Box<ropus::Encoder>);

impl Default for Encoder {
    /// On the board this takes 4 ms for each packet. With complexity 5 it is 9 ms, and
    /// below 32 kbit/s there is no room for the copies against losses.
    fn default() -> Self {
        Self::new(32_000, 0, 10)
    }
}

impl Encoder {
    /// `complexity` is 0 to 10; more sounds a little better and takes more time. `loss`
    /// is how many percent of the packets the encoder expects to get lost: above 0 they
    /// also hold a rough copy of the one before.
    pub fn new(bits_per_second: u32, complexity: u8, loss: u8) -> Self {
        let fec = if loss > 0 {
            InbandFec::Enabled
        } else {
            InbandFec::Disabled
        };
        let encoder = ropus::Encoder::builder(VOICE_RATE, Channels::Mono, Application::Voip)
            .bitrate(Bitrate::Bits(bits_per_second))
            .complexity(complexity)
            .signal(Signal::Voice)
            .packet_loss_perc(loss)
            .inband_fec(fec)
            .build();
        Self(Box::new(encoder.expect("settings of the Opus encoder")))
    }

    /// 20 ms at 16 kHz to a packet.
    pub fn encode(&mut self, samples: &[i16; 2 * VOICE_STEP]) -> Option<Vec<u8>> {
        let mut packet = [0; 1275];
        match self.0.encode(samples, &mut packet) {
            Ok(length) => Some(packet[..length].to_vec()),
            Err(e) => {
                log::error!("Opus encoder: {e}");
                None
            }
        }
    }
}

pub struct Decoder(Box<ropus::Decoder>);

impl Default for Decoder {
    fn default() -> Self {
        // It also takes packets in stereo and makes one channel from them.
        let decoder = ropus::Decoder::new(RATE, Channels::Mono);
        Self(Box::new(decoder.expect("settings of the Opus decoder")))
    }
}

impl Decoder {
    /// Adds the sound of a packet to `out`. A broken packet counts as lost.
    pub fn decode(&mut self, packet: &[u8], out: &mut Vec<i16>) {
        // Not `LONGEST` for all: what is not needed would still be filled with zeros.
        let most = duration(packet).unwrap_or(LONGEST);
        if !self.run(packet, most, DecodeMode::Normal, out) {
            self.conceal(PACKET, out);
        }
    }

    /// Adds `samples` in place of a lost packet, guessed from what was before.
    pub fn conceal(&mut self, samples: usize, out: &mut Vec<i16>) {
        let end = out.len() + samples;
        while out.len() < end && self.run(&[], end - out.len(), DecodeMode::Normal, out) {}
        out.resize(end, 0);
    }

    /// Adds `samples` in place of a lost packet. The packet after it, `next`, may have a
    /// rough copy; otherwise this is the same as [`Self::conceal`].
    pub fn recover(&mut self, next: &[u8], samples: usize, out: &mut Vec<i16>) {
        if !self.run(next, samples, DecodeMode::Fec, out) {
            self.conceal(samples, out);
        }
    }

    fn run(&mut self, packet: &[u8], most: usize, mode: DecodeMode, out: &mut Vec<i16>) -> bool {
        let start = out.len();
        out.resize(start + most, 0);
        let result = self.0.decode(packet, &mut out[start..], mode);
        out.truncate(start + *result.as_ref().unwrap_or(&0));
        result.is_ok_and(|samples| samples > 0)
    }
}

/// How many samples at 48 kHz are in a packet (RFC 6716, section 3.1), `None` if it is
/// not Opus.
pub fn duration(packet: &[u8]) -> Option<usize> {
    let first = *packet.first()?;
    let kind = usize::from(first >> 3);
    let frame = match kind {
        0..12 => [10, 20, 40, 60][kind % 4] * RATE as usize / 1000,
        12..16 => [10, 20][kind % 2] * RATE as usize / 1000,
        _ => (RATE as usize / 400) << (kind % 4),
    };
    let frames = match first & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => usize::from(packet.get(1)? & 0x3F),
    };
    (1..=LONGEST)
        .contains(&(frame * frames))
        .then_some(frame * frames)
}
