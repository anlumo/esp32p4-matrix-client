//! From the 48 kHz of the sound chips to the 16 kHz of the voice.

use crate::{RATE, STEP, VOICE_RATE, VOICE_STEP};

const FACTOR: usize = (RATE / VOICE_RATE) as usize;
const TAPS: usize = 48;

/// Keeps what is below 6.5 kHz and takes one of three samples.
pub struct ToVoice {
    filter: Box<[f32; TAPS]>,
    /// The end of the last step, then the current one.
    samples: Box<[f32; TAPS + STEP]>,
}

impl Default for ToVoice {
    fn default() -> Self {
        // A sinc for 7.6 kHz with a Hamming window; 6 dB down there, and what would come
        // back as a wrong tone below 6 kHz is at least 50 dB down.
        let mut filter = [0.0; TAPS];
        let cut = 2.0 * 7600.0 / RATE as f32;
        for (i, tap) in filter.iter_mut().enumerate() {
            let x = i as f32 - (TAPS - 1) as f32 / 2.0;
            let turn = std::f32::consts::TAU * i as f32 / (TAPS - 1) as f32;
            let angle = std::f32::consts::PI * x * cut;
            *tap = angle.sin() / angle * (0.54 - 0.46 * turn.cos());
        }
        let sum: f32 = filter.iter().sum();
        filter.iter_mut().for_each(|tap| *tap /= sum);
        Self {
            filter: Box::new(filter),
            samples: Box::new([0.0; TAPS + STEP]),
        }
    }
}

impl ToVoice {
    /// `samples` has the step at 48 kHz.
    pub fn step(&mut self, samples: &[i16; STEP]) -> [i16; VOICE_STEP] {
        self.samples.copy_within(STEP.., 0);
        for (to, sample) in self.samples[TAPS..].iter_mut().zip(samples) {
            *to = f32::from(*sample);
        }
        std::array::from_fn(|i| {
            let from = &self.samples[(i + 1) * FACTOR..][..TAPS];
            // Four sums, because the processor would wait for each one before the next.
            let mut sums = [0.0f32; 4];
            let pairs = from.as_chunks::<4>().0.iter();
            for (s, f) in pairs.zip(self.filter.as_chunks::<4>().0) {
                for i in 0..4 {
                    sums[i] = s[i].mul_add(f[i], sums[i]);
                }
            }
            let sum: f32 = sums.iter().sum();
            // `as` stops at the limits.
            sum.round() as i16
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::level;

    /// Loudness of a tone of -3 dB behind the filter.
    fn passes(hz: f32) -> f32 {
        let mut rate = ToVoice::default();
        let tone = |i: usize| (i as f32 * hz / RATE as f32 * std::f32::consts::TAU).sin();
        let mut out = Vec::new();
        for step in 0..20 {
            let samples = std::array::from_fn(|i| (tone(step * STEP + i) * 32767.0) as i16);
            out.extend(rate.step(&samples));
        }
        level(&out[VOICE_STEP..])
    }

    #[test]
    fn speech_passes_and_higher_tones_do_not_come_back_as_wrong_ones() {
        for hz in [100.0, 1000.0, 3000.0, 6000.0] {
            assert!((passes(hz) + 3.0).abs() < 0.5, "{hz} Hz: {}", passes(hz));
        }
        for hz in [10_000.0, 12_000.0, 15_900.0, 20_000.0] {
            assert!(passes(hz) < -50.0, "{hz} Hz: {}", passes(hz));
        }
    }
}
