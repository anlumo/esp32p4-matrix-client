//! Tests of the sound for calls: `audio ...` on TCP port 4211, used by tools/sound.py.
//!
//! - `audio bench`: how long Opus and the echo canceller take
//! - `audio echo SPEAKER NEAR`: a voice from the loudspeaker at SPEAKER percent, and what
//!   the microphones hear of it, with and without echo canceller. NEAR is a second
//!   voice, so many dB below its full loudness, that is added to what the microphones
//!   hear; 0 is none.
//!
//! Answers are a line with the kind and the length in bytes, then the bytes.

use std::io::{self, Write};
use std::time::Duration;

use esp_idf_svc::sys::*;
use log::info;
use p4m_sound::codec::{Decoder, Encoder, LONGEST};
use p4m_sound::echo::Echo;
use p4m_sound::{Ear, PACKET, RATE, STEP, ToVoice, VOICE_STEP, speech};

use crate::board::audio::{self, Audio, ECHO_DELAY, audio, spawn_call};
use crate::settings::Settings;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub fn command(what: &str, to: &mut impl Write) -> io::Result<()> {
    let words: Vec<&str> = what.split_whitespace().collect();
    let number = |i: usize| {
        words
            .get(i)
            .and_then(|w| w.parse::<u32>().ok())
            .unwrap_or(0)
    };
    let (one, two) = (number(1), number(2));
    let result = match words.first() {
        Some(&"bench") => run_call(bench).map(text),
        Some(&"echo") => run_call(move || echo(one, two)).map(|data| ("pcm", data)),
        _ => Err("unknown command".into()),
    };
    let (kind, data) = result.unwrap_or_else(|e| text(format!("error: {e}")));
    writeln!(to, "{kind} {}", data.len())?;
    to.write_all(&data)
}

type Answer = (&'static str, Vec<u8>);

fn text(text: String) -> Answer {
    ("text", text.into_bytes())
}

/// Runs `work` in the task that a call has, and says how much of its stack was not used.
fn run_call<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    let work = || {
        let result = work();
        info!("a call leaves {} bytes of its stack", unused_stack());
        result
    };
    spawn_call("call", work)?.join().map_err(|_| "panic")?
}

fn now() -> i64 {
    unsafe { esp_timer_get_time() }
}

/// How long the pieces of a piece of work take, in microseconds.
#[derive(Clone, Copy, Default)]
struct Times {
    count: u32,
    sum: i64,
    most: i64,
}

impl Times {
    fn measure<T>(&mut self, work: impl FnOnce() -> T) -> T {
        let start = now();
        let result = work();
        self.add(now() - start);
        result
    }

    fn add(&mut self, time: i64) {
        self.count += 1;
        self.sum += time;
        self.most = self.most.max(time);
    }
}

impl std::fmt::Display for Times {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let average = self.sum / i64::from(self.count.max(1));
        write!(f, "{average:5} us, at most {:5} us", self.most)
    }
}

fn bench() -> Result<String> {
    use std::fmt::Write;
    let mut out = String::new();
    // 5 seconds, from the first word on.
    let near = speech::samples(speech::NEAR);
    let mut rate = ToVoice::default();
    let mut times = Times::default();
    let voice: Vec<[i16; VOICE_STEP]> = near.as_chunks::<STEP>().0[..500]
        .iter()
        .map(|step| times.measure(|| rate.step(step)))
        .collect();
    writeln!(out, "10 ms from 48 to 16 kHz: {times}")?;

    for loss in [0, 10] {
        for complexity in [0, 2, 5, 10] {
            for bits in [16_000, 24_000, 32_000] {
                let mut encoder = Encoder::new(bits, complexity, loss);
                let (mut times, mut packets) = (Times::default(), Vec::new());
                for pair in voice.as_chunks::<2>().0 {
                    let samples = pair.as_flattened().try_into()?;
                    breathe(packets.len());
                    packets.push(times.measure(|| encoder.encode(samples)).ok_or("encoder")?);
                }
                let bytes: usize = packets.iter().map(Vec::len).sum();
                let rate = bytes * 8 * 50 / packets.len();
                writeln!(
                    out,
                    "encode {bits} bit/s ({rate}), complexity {complexity:2}, loss {loss:2} %: {times}"
                )?;
                if complexity == 0 {
                    writeln!(
                        out,
                        "decode them: {}",
                        decode(packets.iter().map(Vec::as_slice))
                    )?;
                }
            }
        }
    }
    let packets = speech::packets(speech::FAR).take(500);
    writeln!(out, "decode packets of libopus: {}", decode(packets))?;
    let (mut decoder, mut times) = (Decoder::default(), Times::default());
    for packet in speech::packets(speech::FAR).take(100) {
        decoder.decode(packet, &mut Vec::new());
        times.measure(|| decoder.conceal(PACKET, &mut Vec::with_capacity(PACKET)));
    }
    writeln!(out, "replace a lost packet: {times}")?;

    let far = speech::samples(speech::FAR);
    for noise in [false, true] {
        let mut echo = Echo::new(ECHO_DELAY, noise);
        let mut times = Times::default();
        for (near, far) in voice.iter().zip(far.as_chunks::<STEP>().0) {
            let (far, mut near) = (rate.step(far), *near);
            breathe(times.count as usize);
            times.measure(|| echo.cancel(&far, &mut near));
        }
        writeln!(
            out,
            "10 ms of echo canceller, noise suppression {noise}: {times}"
        )?;
    }
    Ok(out)
}

fn decode<'a>(packets: impl Iterator<Item = &'a [u8]>) -> Times {
    let (mut decoder, mut times) = (Decoder::default(), Times::default());
    let mut sound = Vec::with_capacity(LONGEST);
    for packet in packets {
        sound.clear();
        times.measure(|| decoder.decode(packet, &mut sound));
    }
    times
}

/// The watchdog wants the idle task to run now and then.
fn breathe(count: usize) {
    if count % 50 == 0 {
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn unused_stack() -> u32 {
    unsafe { uxTaskGetStackHighWaterMark(core::ptr::null_mut()) }
}

/// Runs `work` with the loudspeaker at another volume. NVS keeps the user's.
fn with_speaker<T>(percent: u32, work: impl FnOnce(&Audio) -> Result<T>) -> Result<T> {
    let audio = audio().ok_or("no audio")?;
    let settings = Settings::open()?;
    audio.set_speaker(percent.min(80));
    let result = work(audio);
    audio.set_speaker(settings.speaker());
    result
}

/// Four channels at 16 kHz: the loudspeaker, both microphones, and what the others hear.
fn echo(speaker: u32, near: u32) -> Result<Vec<u8>> {
    let far = speech::samples(speech::FAR);
    let voice = if near == 0 {
        Vec::new()
    } else {
        speech::samples(speech::NEAR)
    };
    let gain = 10f32.powf(-(near as f32) / 20.0);
    let mut ear = Ear::new(Some(Echo::new(ECHO_DELAY, false)));
    let far = far.as_chunks::<STEP>().0;
    // After 5 seconds, when the echo canceller has learned.
    let near = |step: usize, i: usize| {
        let at = (step * STEP + i).checked_sub(5 * RATE as usize);
        let sample = at.and_then(|at| voice.get(at)).copied().unwrap_or(0);
        (f32::from(sample) * gain) as i16
    };
    let mut out = Vec::with_capacity(far.len() * VOICE_STEP * 8);
    let mut rates: [ToVoice; 3] = Default::default();
    let (mut before, mut after) = ((0, 0), (0, 0));
    with_speaker(speaker, |audio| {
        let mut step = 0;
        let result = audio.converse(|heard, play| {
            after = audio::gaps();
            if step == 0 {
                before = after;
            }
            let Some(far) = far.get(step) else {
                return false;
            };
            *play = *far;
            let mut heard = *heard;
            for (i, both) in heard.iter_mut().enumerate() {
                let near = near(step, i);
                *both = both.map(|sample| sample.saturating_add(near));
            }
            let [one, two] = [0, 1].map(|channel| heard.map(|both| both[channel]));
            let clean = ear.step(&one, far);
            let loudspeaker = rates[0].step(far);
            let one = rates[1].step(&one);
            let two = rates[2].step(&two);
            for i in 0..VOICE_STEP {
                for sample in [loudspeaker[i], one[i], two[i], clean[i]] {
                    out.extend(sample.to_le_bytes());
                }
            }
            step += 1;
            true
        });
        Ok(result?)
    })?;
    info!(
        "echo: gaps {} out, {} in",
        after.0 - before.0,
        after.1 - before.1
    );
    Ok(out)
}
