//! Measures the recordings of `tools/sound.py <ip> echo ...`:
//!
//!   cargo run --release -p p4m-sound --example echo -- <name> ...
//!
//! The delay from the loudspeaker to the microphones, and how loud the echo is before
//! and after the echo canceller while the loudspeaker plays.

use p4m_sound::echo::Echo;
use p4m_sound::{VOICE_RATE, VOICE_STEP, level};

/// The samples of a WAV file with 16 bits and one channel, as Python writes it.
fn read(path: &str) -> Vec<i16> {
    let data = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let samples = data[44..].as_chunks::<2>().0;
    samples.iter().map(|&s| i16::from_le_bytes(s)).collect()
}

/// Where the two are most alike: milliseconds, and how much (1 is the same).
fn delay(loudspeaker: &[i16], microphone: &[i16]) -> (f32, f32) {
    let most = VOICE_RATE as usize / 5;
    let from = &loudspeaker[..loudspeaker.len() - most];
    let energy = |s: &[i16]| s.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>();
    let whole = energy(from);
    let like = |late: usize| {
        let to = &microphone[late..][..from.len()];
        let both: f64 = from
            .iter()
            .zip(to)
            .map(|(&a, &b)| f64::from(a) * f64::from(b))
            .sum();
        (both.abs() / (whole * energy(to)).sqrt().max(1.0)) as f32
    };
    let best = (0..most)
        .map(|late| (late, like(late)))
        .max_by(|a, b| a.1.total_cmp(&b.1));
    let (late, like) = best.expect("some delay");
    (late as f32 * 1000.0 / VOICE_RATE as f32, like)
}

/// How loud it is `late` steps after the loudspeaker speaks. The median, because in a room
/// where somebody lives, single noises are louder than the echo.
fn while_speaking(loudspeaker: &[i16], heard: &[i16], late: usize) -> f32 {
    let steps = loudspeaker.as_chunks::<VOICE_STEP>().0.iter();
    let heard = heard.as_chunks::<VOICE_STEP>().0;
    let mut levels: Vec<f32> = steps
        .zip(&heard[late..])
        .filter(|(loud, _)| level(*loud) > -30.0)
        .map(|(_, heard)| level(heard))
        .collect();
    let middle = levels.len() / 2;
    *levels.select_nth_unstable_by(middle, f32::total_cmp).1
}

fn main() {
    for name in std::env::args().skip(1) {
        let [loudspeaker, one, two, clean] = ["loudspeaker", "microphone1", "microphone2", "clean"]
            .map(|channel| read(&format!("{name}-{channel}.wav")));
        let (first, second) = (delay(&loudspeaker, &one), delay(&loudspeaker, &two));
        println!("{name}: loudspeaker {:.1} dB", level(&loudspeaker));
        println!(
            "  delay: {:.1} ms ({:.2}), {:.1} ms ({:.2})",
            first.0, first.1, second.0, second.1
        );
        let late = (first.0 / 10.0).round() as usize;
        // The first five seconds, when the canceller still learns, and the rest.
        let begin = 5 * VOICE_RATE as usize;
        let loud = |heard: &[i16]| {
            (
                while_speaking(
                    &loudspeaker[..begin],
                    &heard[..begin + late * VOICE_STEP],
                    late,
                ),
                while_speaking(&loudspeaker[begin..], &heard[begin..], late),
            )
        };
        let again = |microphone: &[i16]| -> Vec<i16> {
            let mut echo = Echo::new(20, false);
            let steps = microphone.as_chunks::<VOICE_STEP>().0.iter();
            steps
                .zip(loudspeaker.as_chunks::<VOICE_STEP>().0)
                .flat_map(|(heard, played)| {
                    let mut heard = *heard;
                    echo.cancel(played, &mut heard);
                    heard
                })
                .collect()
        };
        for (what, heard) in [
            ("microphone 1", &one),
            ("microphone 2", &two),
            ("cleaned on the board", &clean),
            ("microphone 1, cleaned on the PC", &again(&one)),
            ("microphone 2, cleaned on the PC", &again(&two)),
        ] {
            let (learning, later) = loud(heard);
            println!("  {what}: {learning:.1} dB in the first 5 s, then {later:.1} dB");
        }
    }
}
