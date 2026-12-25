//! What a telephone sounds like: ringing, and the tones that tell the caller what happens.

use std::f32::consts::TAU;

use crate::{RATE, STEP};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    None,
    /// Somebody calls us.
    Ring,
    /// It rings at the others.
    Dial,
    /// They do not want to, or nobody is there any more.
    Busy,
}

/// A piece of a tone: pitch in Hz (0 is silence), length in milliseconds.
type Note = (f32, u32);

const RING: [Note; 9] = [
    (784.0, 140),
    (988.0, 140),
    (1175.0, 140),
    (988.0, 140),
    (784.0, 140),
    (988.0, 140),
    (1175.0, 140),
    (988.0, 300),
    (0.0, 1720),
];
// As the telephone network in Germany and Austria has them, but with less silence.
const DIAL: [Note; 2] = [(425.0, 1000), (0.0, 3000)];
const BUSY: [Note; 2] = [(425.0, 480), (0.0, 480)];

/// So long a note takes to begin and to end, or it clicks.
const SOFT: u32 = RATE / 200;

impl Tone {
    fn notes(self) -> (&'static [Note], f32) {
        match self {
            Self::None => (&[], 0.0),
            Self::Ring => (&RING, 0.4),
            // Speech comes next, at the same volume.
            Self::Dial => (&DIAL, 0.1),
            Self::Busy => (&BUSY, 0.1),
        }
    }
}

/// Makes the tones in steps of 10 ms.
#[derive(Default)]
pub struct Tones {
    tone: Tone,
    note: usize,
    /// Samples of the note that were already played.
    at: u32,
}

impl Tones {
    /// Adds the next 10 ms to `out`. Another tone begins at its start.
    pub fn step(&mut self, tone: Tone, out: &mut [i16; STEP]) {
        if tone != self.tone {
            *self = Self {
                tone,
                ..Default::default()
            };
        }
        let (notes, loudness) = tone.notes();
        if notes.is_empty() {
            return;
        }
        for sample in out {
            let (pitch, milliseconds) = notes[self.note];
            let length = RATE / 1000 * milliseconds;
            if pitch > 0.0 {
                let turn = self.at as f32 * pitch / RATE as f32;
                let end = self.at.min(length - 1 - self.at).min(SOFT) as f32 / SOFT as f32;
                let value = (turn.fract() * TAU).sin() * end * loudness * 32767.0;
                *sample = sample.saturating_add(value as i16);
            }
            self.at += 1;
            if self.at == length {
                (self.at, self.note) = (0, (self.note + 1) % notes.len());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::level;

    /// Loudness of each 100 ms.
    fn play(tones: &mut Tones, tone: Tone, count: usize) -> Vec<f32> {
        let mut tenth = || {
            let mut sound = Vec::new();
            for _ in 0..10 {
                let mut out = [0; STEP];
                tones.step(tone, &mut out);
                sound.extend(out);
            }
            level(&sound)
        };
        (0..count).map(|_| tenth()).collect()
    }

    #[test]
    fn the_dial_tone_comes_and_goes() {
        let levels = play(&mut Tones::default(), Tone::Dial, 50);
        for (i, level) in levels.iter().enumerate() {
            let on = i % 40 < 10;
            assert_eq!(*level > -30.0, on, "{level} dB after {i} tenths");
        }
    }

    #[test]
    fn another_tone_begins_at_its_start() {
        let mut tones = Tones::default();
        play(&mut tones, Tone::Dial, 15);
        assert!(play(&mut tones, Tone::Ring, 1)[0] > -20.0);
        assert!(play(&mut tones, Tone::None, 1)[0] < -100.0);
    }
}
