//! Makes a piece of sound shorter or longer without changing how high it is: takes out
//! or repeats one or more periods of the voice, where that is heard least.

use crate::RATE;

/// Lengths that can be taken out or repeated: 2.5 to 10 ms.
const SHORTEST: usize = RATE as usize / 400;
const LONGEST: usize = RATE as usize / 100;
/// One piece fades into the other.
const FADE: usize = RATE as usize / 200;
/// Comparing every third sample is enough to find the period.
const COARSE: usize = 3;

/// The distance in which the sound is most like at its start.
fn period(samples: &[i16]) -> usize {
    let score = |distance: usize| {
        let (mut both, mut energy) = (0.0f32, 1.0f32);
        for i in (0..FADE).step_by(COARSE) {
            let (a, b) = (f32::from(samples[i]), f32::from(samples[i + distance]));
            both += a * b;
            energy += b * b;
        }
        both / energy.sqrt()
    };
    let mut best = (f32::MIN, LONGEST);
    for distance in (SHORTEST..=LONGEST).step_by(COARSE) {
        let score = score(distance);
        if score > best.0 {
            best = (score, distance);
        }
    }
    best.1
}

/// From `a` to `b`, `at` goes from 0 to `FADE`.
fn fade(a: i16, b: i16, at: usize) -> i16 {
    let (a, b, at) = (i32::from(a), i32::from(b), at as i32);
    (a + (b - a) * at / FADE as i32) as i16
}

/// Shortens (or lengthens) `samples` from `start` on; the ends stay as they are, so that
/// it fits to its neighbours. The result is the change in samples, 0 if there is not
/// enough sound.
pub fn stretch(samples: &mut Vec<i16>, start: usize, longer: bool) -> i64 {
    let piece = &samples[start..];
    if piece.len() < LONGEST + FADE {
        return 0;
    }
    let distance = period(piece);
    if longer {
        let again: Vec<i16> = (0..distance)
            .map(|i| match i {
                0..FADE => fade(piece[distance + i], piece[i], i),
                _ => piece[i],
            })
            .collect();
        // Periods can be shorter than the fade; the rest of it is then very similar.
        let at = start + distance;
        samples.splice(at..at, again);
        distance as i64
    } else {
        for i in 0..FADE {
            samples[start + i] = fade(samples[start + i], samples[start + distance + i], i);
        }
        samples.drain(start + FADE..start + FADE + distance);
        -(distance as i64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, samples: usize) -> Vec<i16> {
        let sample = |i: usize| (i as f32 * hz / RATE as f32 * std::f32::consts::TAU).sin();
        (0..samples)
            .map(|i| (sample(i) * 10_000.0) as i16)
            .collect()
    }

    #[test]
    fn a_tone_stays_a_tone() {
        for hz in [110.0, 220.0, 330.0, 440.0] {
            let step = |s: &[i16]| s.windows(2).map(|w| (w[1] - w[0]).abs()).max().unwrap();
            let original = tone(hz, 960);
            for longer in [false, true] {
                let mut samples = original.clone();
                let change = stretch(&mut samples, 0, longer);
                assert_eq!(samples.len() as i64, 960 + change);
                assert_eq!(change > 0, longer);
                assert_eq!(samples[0], original[0]);
                assert_eq!(samples.last(), original.last());
                // No jumps.
                let (before, after) = (step(&original), step(&samples));
                assert!(after <= before * 13 / 10, "{hz} Hz: {before}, {after}");
            }
        }
    }

    #[test]
    fn too_little_sound_stays_as_it_is() {
        let mut samples = tone(200.0, 960);
        assert_eq!(stretch(&mut samples, 400, false), 0);
        assert_eq!(samples.len(), 960);
    }
}
