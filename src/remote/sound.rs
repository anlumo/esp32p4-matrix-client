//! Tests of the sound for calls: `audio ...` on TCP port 4211, used by tools/sound.py.
//!
//! - `audio bench`: how long Opus and the echo canceller take
//! - `audio echo SPEAKER NEAR`: a voice from the loudspeaker at SPEAKER percent, and what
//!   the microphones hear of it, with and without echo canceller. NEAR is a second
//!   voice, so many dB below its full loudness, that is added to what the microphones
//!   hear; 0 is none.
//! - `audio call SPEAKER SECONDS`: everything a call needs, in the background
//! - `audio report`: how the call is doing
//!
//! Answers are a line with the kind and the length in bytes, then the bytes.

use std::io::{self, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use esp_idf_svc::sys::*;
use log::info;
use p4m_sound::codec::{Decoder, Encoder, LONGEST};
use p4m_sound::echo::Echo;
use p4m_sound::{Ear, Listener, PACKET, RATE, STEP, Talker, ToVoice, VOICE_STEP, speech};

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
        Some(&"call") => start_call(one, two),
        Some(&"report") => Ok(text(REPORT.lock().unwrap().clone())),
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

fn free(caps: u32) -> usize {
    unsafe { heap_caps_get_free_size(caps) / 1024 }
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

static REPORT: Mutex<String> = Mutex::new(String::new());

/// Microseconds that each core had nothing to do.
static IDLE: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static LAST: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

/// The idle task calls this again and again. Short times between two calls are idle
/// time; in longer ones another task was running.
unsafe extern "C" fn count_idle() -> bool {
    let core = esp_idf_svc::hal::cpu::core() as usize;
    let time = now() as u32;
    let passed = time.wrapping_sub(LAST[core].swap(time, Ordering::Relaxed));
    if passed < 10 {
        IDLE[core].fetch_add(passed, Ordering::Relaxed);
    }
    // Do not sleep, or there is nothing to count.
    false
}

fn start_call(speaker: u32, seconds: u32) -> Result<Answer> {
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if RUNNING.swap(true, Ordering::Relaxed) {
        return Err("there is a call already".into());
    }
    for core in 0..2 {
        unsafe { esp_register_freertos_idle_hook_for_cpu(Some(count_idle), core) };
    }
    let before = memory();
    spawn_call("call", move || {
        if let Err(e) = call(speaker, seconds, before) {
            *REPORT.lock().unwrap() = format!("error: {e}");
        }
        for core in 0..2 {
            unsafe { esp_deregister_freertos_idle_hook_for_cpu(Some(count_idle), core) };
        }
        RUNNING.store(false, Ordering::Relaxed);
    })?;
    Ok(text("started\n".into()))
}

/// Free KB, internal and PSRAM.
fn memory() -> (usize, usize) {
    (free(MALLOC_CAP_INTERNAL), free(MALLOC_CAP_SPIRAM))
}

fn call(speaker: u32, seconds: u32, before: (usize, usize)) -> Result<()> {
    let mut ear = Ear::new(Some(Echo::new(ECHO_DELAY, false)));
    let (mut talker, mut listener) = (Talker::default(), Listener::default());
    let packets: Vec<_> = speech::packets(speech::FAR).collect();
    // A network with 0 to 40 ms jitter that loses 2 %.
    let mut random = 1u32;
    let mut random = move || {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        random % 1000
    };
    let mut on_the_way = std::collections::BTreeMap::new();
    let (mut listening, mut steps) = (Times::default(), 0);
    let start = now();
    let gaps = audio::gaps();
    let mut idle = [0u64; 2];
    let mut idle_before = [0, 1].map(|core: usize| IDLE[core].load(Ordering::Relaxed));
    let mut last = start;
    // The longest that it took from one step to the next.
    let mut most = 0;
    let listen = |play: &mut [i16; STEP]| {
        let begin = now();
        most = most.max(begin - last);
        last = begin;
        let time = begin / 1000;
        if steps % 2 == 0 {
            let number = steps / 2;
            if random() >= 20 {
                on_the_way.insert((time + i64::from(random() % 40), number), number);
            }
        }
        while let Some(entry) = on_the_way.first_entry() {
            if entry.key().0 > time {
                break;
            }
            let number = entry.remove();
            let packet = packets[number % packets.len()].to_vec();
            listener.push(number as u16, (number * PACKET) as u32, packet, time);
        }
        listening.measure(|| listener.step(play, time));
        steps += 1;
        if steps % 1000 == 0 {
            for core in 0..2 {
                let count = IDLE[core].load(Ordering::Relaxed);
                idle[core] += u64::from(count.wrapping_sub(idle_before[core]));
                idle_before[core] = count;
            }
            let passed = now() - start;
            let busy = idle.map(|idle| 100.0 - idle as f32 * 100.0 / passed as f32);
            let new = audio::gaps();
            let report = format!(
                "after {} s:\n\
                 listen, 10 ms: {listening}, {:.1} ms between two at most\n\
                 cores busy: {:.1} %, {:.1} %\n\
                 gaps: {} out, {} in\n\
                 KB free, internal and PSRAM: {:?}, before {before:?}; stack {} bytes\n\
                 {:?}\n",
                passed / 1_000_000,
                most as f32 / 1000.0,
                busy[0],
                busy[1],
                new.0 - gaps.0,
                new.1 - gaps.1,
                memory(),
                unused_stack(),
                listener.stats(),
            );
            *REPORT.lock().unwrap() = report;
        }
        steps < seconds as usize * 100
    };
    let (mut talking, mut bytes) = (Times::default(), 0);
    let talk = |voice: &[i16; VOICE_STEP]| {
        let begin = now();
        if let Some(packet) = talker.step(voice) {
            talking.add(now() - begin);
            bytes += packet.len();
        }
    };
    let late = with_speaker(speaker, |audio| Ok(audio.call(&mut ear, listen, talk)?))?;
    let rate = bytes * 8 / seconds.max(1) as usize;
    *REPORT.lock().unwrap() +=
        &format!("encode, 20 ms: {talking}, {rate} bit/s\nlate: {late}\nthe call is over\n");
    Ok(())
}
