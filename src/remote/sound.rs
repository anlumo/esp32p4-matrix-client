//! Tests of the sound for calls: `audio ...` on TCP port 4211, used by tools/sound.py.
//!
//! - `audio bench`: how long Opus takes
//!
//! Answers are a line with the kind and the length in bytes, then the bytes.

use std::io::{self, Write};
use std::time::Duration;

use esp_idf_svc::sys::*;
use log::info;
use p4m_sound::codec::{Decoder, Encoder, LONGEST};
use p4m_sound::{PACKET, STEP, ToVoice, VOICE_STEP, speech};

use crate::board::audio::spawn_call;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub fn command(what: &str, to: &mut impl Write) -> io::Result<()> {
    let result = match what {
        "bench" => run_call(bench).map(text),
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
        .map(|step| times.measure(|| rate.step(step.iter().copied())))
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
