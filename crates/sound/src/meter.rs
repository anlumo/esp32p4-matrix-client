//! Listens for a test tone in what is played or heard.

use std::f32::consts::TAU;

use crate::{RATE, STEP, level};

/// 2 seconds in steps of 10 ms. The beeps of a browser's made-up microphone are 1 second
/// apart.
const MEMORY: usize = 200;

pub struct Meter {
    /// Half of the sine and cosine of the pitch.
    waves: Vec<(f32, f32)>,
    /// Loudness of the last steps in dB, and how much of it is the tone, 0 to 1.
    steps: Vec<(f32, f32)>,
    next: usize,
}

impl Meter {
    /// `pitch` in Hz, a multiple of 100, so that whole waves fit into 10 ms.
    pub fn new(pitch: u32) -> Self {
        let wave = |i: usize| {
            let turn = (i as u32 * pitch % RATE) as f32 / RATE as f32;
            (turn * TAU).sin_cos()
        };
        Self {
            waves: (0..STEP).map(wave).collect(),
            steps: vec![(-120.0, 0.0); MEMORY],
            next: 0,
        }
    }

    pub fn step(&mut self, sound: &[i16; STEP]) {
        let (mut all, mut sine, mut cosine) = (0.0f32, 0.0f32, 0.0f32);
        for (&sample, (s, c)) in sound.iter().zip(&self.waves) {
            let sample = f32::from(sample);
            all += sample * sample;
            sine += sample * s;
            cosine += sample * c;
        }
        let tone = (sine * sine + cosine * cosine) * 2.0 / STEP as f32;
        self.steps[self.next] = (level(sound), tone / all.max(1.0));
        self.next = (self.next + 1) % MEMORY;
    }

    /// The loudest 10 ms of the last 2 seconds: dB, and how much of it is the tone.
    pub fn loudest(&self) -> (f32, f32) {
        let steps = self.steps.iter().copied();
        steps.max_by(|a, b| a.0.total_cmp(&b.0)).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tones::{Tone, Tones};

    #[test]
    fn it_knows_its_tone() {
        let mut right = Meter::new(400);
        let mut wrong = Meter::new(400);
        let mut dial = Tones::default();
        for step in 0..MEMORY {
            let sample = |i: usize| {
                let time = (step * STEP + i) as f32 / RATE as f32;
                ((time * 400.0).fract() * TAU).sin() * 3276.0
            };
            right.step(&std::array::from_fn(|i| sample(i) as i16));
            let mut out = [0; STEP];
            dial.step(Tone::Ring, &mut out);
            wrong.step(&out);
        }
        let (level, share) = right.loudest();
        assert!(
            (level + 23.0).abs() < 0.5 && share > 0.99,
            "{level} {share}"
        );
        assert!(wrong.loudest().1 < 0.1);
    }
}
