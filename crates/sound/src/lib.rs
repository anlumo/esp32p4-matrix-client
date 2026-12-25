//! Sound of a call without the hardware. [`Ear`] takes our voice out of what the
//! microphone hears, without the echo of the loudspeaker, and [`Talker`] makes Opus
//! packets from it. [`Listener`] makes sound from the packets of one participant. All work
//! in steps of 10 ms and never wait.
//!
//! The board's sound chips run at 48 kHz. Our own voice is sent with 16 kHz: that has
//! all of speech, and the echo canceller needs a third of the time. What the others say
//! is played with 48 kHz.
//!
//! To make them takes a deep stack, about 100 KB. The steps need a third of that.

pub mod codec;
pub mod echo;
pub mod jitter;
mod listener;
pub mod meter;
mod rate;
#[cfg(feature = "speech")]
pub mod speech;
mod stretch;
mod talker;
pub mod tones;

pub use listener::{Listener, Stats};
pub use rate::ToVoice;
pub use talker::{Ear, Talker};

/// Samples per second of the loudspeaker and the microphones, and of the time stamps in
/// RTP packets with Opus.
pub const RATE: u32 = 48_000;
/// Samples per second of our voice.
pub const VOICE_RATE: u32 = 16_000;
/// 10 ms, the step in which everything works.
pub const STEP: usize = RATE as usize / 100;
pub const VOICE_STEP: usize = VOICE_RATE as usize / 100;
/// How far the RTP time goes on with each packet of [`Talker`]: 20 ms.
pub const PACKET: usize = 2 * STEP;

/// Loudness of a piece of sound in dB, 0 is the most there is.
pub fn level(samples: &[i16]) -> f32 {
    let sum: f32 = samples.iter().map(|&s| f32::from(s) * f32::from(s)).sum();
    let mean = sum / samples.len().max(1) as f32 / (32768.0 * 32768.0);
    10.0 * mean.max(1e-12).log10()
}
