//! Exposure of the camera when something bright is in front of it, like a phone with a QR
//! code in a dim room. The automatics of the sensor look at the whole picture, and then the
//! phone is only a white spot. Here the middle of the picture decides.

/// 10 ms in lines of the sensor. Lamps go bright and dark once in this time.
pub const STEP: u32 = 491;
/// Sixteenths, as the sensor counts.
const LEAST_GAIN: u32 = 16;
const MOST_GAIN: u32 = 0x3E0;
/// More gain means more noise, but a hand does not hold a phone still for 30 ms.
const GOOD_GAIN: u32 = 8 * 16;
const LEAST_LINES: u32 = 8;

/// The brightness has these limits, see `yuv_range` of the ISP.
const BLACK: f32 = 16.0;
const RANGE: f32 = 219.0;
/// From here on it can be any amount of light.
const FULL: u8 = 230;
/// For the bright parts, with room for even brighter ones.
const WANTED: f32 = 200.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exposure {
    pub lines: u32,
    /// In sixteenths.
    pub gain: u32,
}

impl Exposure {
    /// `light` is lines times gain.
    fn new(light: u32) -> Self {
        let steps = (1..3).find(|steps| light / (steps * STEP) <= GOOD_GAIN);
        let lines = (steps.unwrap_or(3) * STEP).min(light / LEAST_GAIN);
        let lines = lines.max(LEAST_LINES);
        let gain = (light / lines).clamp(LEAST_GAIN, MOST_GAIN);
        Self { lines, gain }
    }

    /// The next one, after a picture whose bright parts are like `bright`. `None` when it
    /// is good already, or there is no better one.
    pub fn next(self, bright: u8) -> Option<Self> {
        let light = |bright: f32| ((bright - BLACK).max(1.0) / RANGE).powf(1.0 / 0.6);
        let factor = if bright >= FULL {
            0.25
        } else {
            (light(WANTED) / light(bright.into())).clamp(0.25, 4.0)
        };
        if (0.8..1.25).contains(&factor) {
            return None;
        }
        let next = Self::new(((self.lines * self.gain) as f32 * factor) as u32);
        (next != self).then_some(next)
    }
}

/// How bright the bright parts in the middle of a picture are: one pixel in twenty there is
/// brighter. `lines` are those of the camera, "U Y Y" and "V Y Y" in turns.
pub fn brightness_in_the_middle(lines: &[u8], width: usize) -> u8 {
    let bytes = width * 3 / 2;
    let height = lines.len() / bytes;
    let mut counts = [0_u32; 256];
    // Every fourth line and every eighth pixel are enough.
    for line in lines
        .chunks_exact(bytes)
        .take(height * 3 / 4)
        .skip(height / 4)
        .step_by(4)
    {
        for three in line[bytes / 4 / 3 * 3..bytes * 3 / 4]
            .chunks_exact(3)
            .step_by(4)
        {
            counts[usize::from(three[1])] += 1;
        }
    }
    let mut brighter = counts.iter().sum::<u32>() / 20;
    let found = (0..=u8::MAX).rev().find(|value| {
        let count = counts[usize::from(*value)];
        let here = count > brighter;
        brighter = brighter.saturating_sub(count);
        here
    });
    found.unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the camera makes of light, 1.0 being the most at one line and no gain.
    fn seen(light: f32, exposure: Exposure) -> u8 {
        let light = light * (exposure.lines * exposure.gain) as f32;
        (light.min(1.0).powf(0.6) * RANGE + BLACK) as u8
    }

    #[test]
    fn it_finds_the_right_exposure_quickly() {
        // From a room where the sensor takes all it can get.
        let start = Exposure::new(3 * STEP * MOST_GAIN);
        assert_eq!((start.lines, start.gain), (3 * STEP, MOST_GAIN));
        // From light like that of the sun on paper to a room that is almost too dark.
        for power in 0..12 {
            let light = 1.0 / (400.0 * 2_f32.powi(power));
            let mut exposure = start;
            let mut steps = 0;
            while let Some(next) = exposure.next(seen(light, exposure)) {
                exposure = next;
                steps += 1;
                assert!(steps < 12, "{light}: still at {exposure:?}");
            }
            let bright = seen(light, exposure);
            assert!(
                // As close as `next` wants it, and never at the limit.
                (176..FULL).contains(&bright),
                "{light}: {bright}, {exposure:?}"
            );
        }
    }

    #[test]
    fn in_the_dark_it_takes_all_there_is() {
        let mut exposure = Exposure::new(STEP * LEAST_GAIN);
        while let Some(next) = exposure.next(20) {
            exposure = next;
        }
        assert_eq!(exposure, Exposure::new(3 * STEP * MOST_GAIN));
    }

    #[test]
    fn short_exposures_come_before_gain() {
        assert_eq!(
            Exposure::new(STEP * 100),
            Exposure {
                lines: STEP,
                gain: 100
            }
        );
        assert_eq!(
            Exposure::new(STEP * 200),
            Exposure {
                lines: 2 * STEP,
                gain: 100
            }
        );
        assert_eq!(
            Exposure::new(1600),
            Exposure {
                lines: 100,
                gain: 16
            }
        );
    }

    #[test]
    fn only_the_middle_counts() {
        const W: usize = 1280;
        const H: usize = 720;
        let picture = |phone: usize| {
            let lines = (0..H).flat_map(|y| {
                (0..W / 2).flat_map(move |x| {
                    let inside = x.abs_diff(W / 4) < phone / 2 && y.abs_diff(H / 2) < phone;
                    let y = if inside { 180 } else { 60 };
                    // A bright lamp at the edge.
                    let y = if x < 60 { 235 } else { y };
                    [128, y, y]
                })
            });
            lines.collect::<Vec<u8>>()
        };
        assert_eq!(brightness_in_the_middle(&picture(100), W), 180);
        assert_eq!(brightness_in_the_middle(&picture(0), W), 60);
    }
}
