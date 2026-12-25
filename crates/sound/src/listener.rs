use crate::codec::Decoder;
use crate::jitter::{JitterBuffer, Next};
use crate::stretch::stretch;
use crate::{RATE, STEP};

/// So many milliseconds may the sound be behind its time, and before it. The second is
/// worse, because then packets come too late.
const BEHIND: i64 = 12;
const BEFORE: i64 = 5;

/// What happened so far, in packets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub played: u32,
    /// Did not come, or too late, and were replaced.
    pub lost: u32,
    /// Came too late.
    pub late: u32,
    /// How often the sound was made shorter and longer.
    pub shorter: u32,
    pub longer: u32,
    /// Milliseconds a packet is held back.
    pub delay: u32,
}

/// From the packets of one participant to the loudspeaker.
#[derive(Default)]
pub struct Listener {
    buffer: JitterBuffer,
    decoder: Decoder,
    /// Decoded and not yet played.
    sound: Vec<i16>,
    stats: Stats,
}

impl Listener {
    /// A packet arrived. `sequence` and `timestamp` are those of RTP, `now` is any clock
    /// in milliseconds, the same as for [`Self::step`].
    pub fn push(&mut self, sequence: u16, timestamp: u32, payload: Vec<u8>, now: i64) {
        self.buffer.push(sequence, timestamp, payload, now);
    }

    /// Adds the next 10 ms to `out`, so that several participants can speak at once.
    /// `false` if there is nothing to hear.
    pub fn step(&mut self, out: &mut [i16; STEP], now: i64) -> bool {
        while self.sound.len() < STEP {
            // What is still there is played before the new packet.
            let waiting = (self.sound.len() * 1000 / RATE as usize) as i64;
            if !self.more(now + waiting) {
                break;
            }
        }
        let count = self.sound.len().min(STEP);
        for (to, sample) in out.iter_mut().zip(self.sound.drain(..count)) {
            *to = to.saturating_add(sample);
        }
        count > 0
    }

    fn more(&mut self, now: i64) -> bool {
        let start = self.sound.len();
        match self.buffer.pull(now) {
            Next::Packet(packet) => {
                self.decoder.decode(&packet, &mut self.sound);
                self.stats.played += 1;
            }
            Next::Lost(samples, next) => {
                match next {
                    Some(next) => self.decoder.recover(&next, samples, &mut self.sound),
                    None => self.decoder.conceal(samples, &mut self.sound),
                }
                self.stats.lost += 1;
            }
            // The decoder goes on with the noise of the background.
            Next::Pause(samples) => self.decoder.conceal(samples, &mut self.sound),
            Next::Nothing => return false,
        }
        let excess = self.buffer.excess();
        if !(-BEFORE..=BEHIND).contains(&excess) {
            let change = stretch(&mut self.sound, start, excess < 0);
            self.buffer.stretched(change);
            self.stats.shorter += u32::from(change < 0);
            self.stats.longer += u32::from(change > 0);
        }
        true
    }

    pub fn stats(&self) -> Stats {
        Stats {
            late: self.buffer.late,
            delay: self.buffer.delay() as u32,
            ..self.stats
        }
    }
}
