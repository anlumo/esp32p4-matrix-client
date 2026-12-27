//! Tests of calls: `call ...` on TCP port 4211, used by testserver/test_board.py. Most of
//! the commands are those of `p4m_app::commands`. In addition:
//!
//! - `tone HZ`: say this tone instead of what the microphone hears; 0 is the microphone
//! - `loop 1`: say what the loudspeaker gets, to measure the delay; `loop 0`
//! - `volume PERCENT`: of the loudspeaker until the next start; the user's stays stored
//! - `offline SECONDS`: leave the WiFi for so long
//! - `hear`: how loud the loudest 10 ms of the last 2 seconds are that the loudspeaker
//!   got, how much of that is a tone of 400 Hz, and what the microphone hears in dB
//! - `energy`: of our voice since the last time, a loud second is 1
//! - `crypto BYTES`: how long the encryption of packets of this size takes
//! - `gaps`: buffers of 5 ms that came too late so far, for the loudspeaker and from the
//!   microphones; the free memory
//! - `room 1`: the camera of the next call shows the room; `room 0`: coloured bars, as
//!   after every start, so that no test films somebody
//! - `pictures`: of somebody else that got onto the glass so far, and how the camera's
//!   last 10 s went
//! - `load`: how busy the tasks were since the last time. It holds up everything for a
//!   moment, so ask before and after a measurement.
//! - `power`: voltage at the connector for the battery, temperature of the chip, its clock,
//!   and `wifi_ps_type_t`
//! - `threads`: bytes of internal memory that 50 threads leave behind
//! - `blocks`: what is in use in the internal memory, as SIZE:COUNT
//! - `profile CORE SECONDS`: for tools/profile.py
//!
//! Answers are a line with the length in bytes, then the text.

use core::ffi::c_void;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys::{
    EspError, MALLOC_CAP_INTERNAL, heap_caps_get_free_size, heap_caps_walk, walker_block_info_t,
    walker_heap_into_t,
};
use p4m_app::matrix::Matrix;
use p4m_sound::meter::Meter;
use p4m_sound::{STEP, VOICE_RATE, VOICE_STEP, level};

use crate::board::audio;
use crate::board::gcm::hardware;
use crate::board::load::Load;
use crate::board::ov5647::Sensor;
use crate::board::video::{Control, Video};
use crate::screen::VIDEO_PICTURES;

/// What the made-up microphone of Chromium beeps.
const BEEP: u32 = 400;

static METER: Mutex<Option<Meter>> = Mutex::new(None);
static TONE: AtomicU32 = AtomicU32::new(0);
/// Where the tone is.
static SAMPLE: AtomicU32 = AtomicU32::new(0);
/// What was played last, at the rate of our voice, while that is on.
static LOOP: Mutex<Option<[i16; VOICE_STEP]>> = Mutex::new(None);
/// Of our voice; 1 is the loudest sound for a second.
static ENERGY: Mutex<f32> = Mutex::new(0.0);
/// Of the microphone, in -dB.
static QUIET: AtomicU32 = AtomicU32::new(120);

static ROOM: AtomicBool = AtomicBool::new(false);
/// The bars are on, or the room may be seen.
static MAY_SEND: AtomicBool = AtomicBool::new(false);
/// Of the last call with a camera.
static CAMERA: Mutex<Option<Arc<Control>>> = Mutex::new(None);

pub fn camera_starts() {
    MAY_SEND.store(false, Ordering::Relaxed);
}

pub fn may_send() -> bool {
    MAY_SEND.load(Ordering::Relaxed)
}

pub fn camera_started(video: &Video) -> Result<(), EspError> {
    *CAMERA.lock().unwrap() = Some(video.control.clone());
    if !ROOM.load(Ordering::Relaxed) {
        Sensor::find()?.show_bars()?;
        // Those that the camera and the encoder have already are of the room.
        std::thread::sleep(Duration::from_millis(300));
    }
    MAY_SEND.store(true, Ordering::Relaxed);
    Ok(())
}

pub fn heard(play: &[i16; STEP]) {
    let mut meter = METER.lock().unwrap();
    meter.get_or_insert_with(|| Meter::new(BEEP)).step(play);
    if let Some(last) = &mut *LOOP.lock().unwrap() {
        *last = std::array::from_fn(|i| play[i * STEP / VOICE_STEP]);
    }
}

pub fn voice(voice: &[i16; VOICE_STEP]) -> [i16; VOICE_STEP] {
    let square = |&sample: &i16| (f32::from(sample) / 32767.0).powi(2);
    *ENERGY.lock().unwrap() += voice.iter().map(square).sum::<f32>() / VOICE_RATE as f32;
    QUIET.store(-level(voice) as u32, Ordering::Relaxed);
    if let Some(last) = *LOOP.lock().unwrap() {
        return last;
    }
    let pitch = TONE.load(Ordering::Relaxed);
    if pitch == 0 {
        return *voice;
    }
    let start = SAMPLE.fetch_add(VOICE_STEP as u32, Ordering::Relaxed);
    std::array::from_fn(|i| {
        let turn = (start.wrapping_add(i as u32) % VOICE_RATE * pitch % VOICE_RATE) as f32;
        ((turn / VOICE_RATE as f32 * std::f32::consts::TAU).sin() * 6000.0) as i16
    })
}

/// Bytes of internal memory that 50 threads leave behind; each has waited once, because
/// that makes thread-local values. See `cleanup` in src/tasks.rs.
fn left_by_threads() -> i32 {
    let run = || {
        let (to, from) = std::sync::mpsc::channel::<()>();
        let other = std::thread::spawn(move || from.recv());
        std::thread::sleep(Duration::from_millis(2));
        drop(to);
        let _ = other.join();
    };
    let free = || {
        std::thread::sleep(Duration::from_millis(500));
        unsafe { heap_caps_get_free_size(MALLOC_CAP_INTERNAL) as i32 }
    };
    run();
    let before = free();
    (0..50).for_each(|_| run());
    before - free()
}

/// How many blocks of which size are in use in the internal memory. Two answers compared
/// show what grows.
fn blocks() -> String {
    const SIZES: usize = 400;
    struct Sizes([(usize, u32); SIZES]);
    unsafe extern "C" fn count(
        _: walker_heap_into_t,
        block: walker_block_info_t,
        sizes: *mut c_void,
    ) -> bool {
        // SAFETY: only `blocks` passes this function on, with its own list. The heap is
        // locked, so nothing here may allocate.
        let Sizes(sizes) = unsafe { &mut *sizes.cast::<Sizes>() };
        if block.used
            && let Some(entry) = sizes.iter_mut().find(|e| e.1 == 0 || e.0 == block.size)
        {
            *entry = (block.size, entry.1 + 1);
        }
        true
    }
    let mut sizes = Box::new(Sizes([(0, 0); SIZES]));
    unsafe { heap_caps_walk(MALLOC_CAP_INTERNAL, Some(count), (&raw mut *sizes).cast()) };
    sizes.0.sort_unstable();
    let used = sizes.0.iter().filter(|e| e.1 > 0);
    used.map(|(size, n)| format!("{size}:{n} ")).collect()
}

pub fn command(line: &str, matrix: &Matrix, to: &mut impl Write) -> io::Result<()> {
    static LAST: Mutex<Option<Load>> = Mutex::new(None);
    let (what, rest) = line.split_once(' ').unwrap_or((line, ""));
    let answer = match what {
        "tone" => {
            TONE.store(rest.parse().unwrap_or(0), Ordering::Relaxed);
            "ok\n".into()
        }
        "loop" => {
            *LOOP.lock().unwrap() = (rest == "1").then_some([0; VOICE_STEP]);
            "ok\n".into()
        }
        "volume" => {
            if let (Some(audio), Ok(percent)) = (audio::audio(), rest.parse()) {
                audio.set_speaker(percent);
            }
            "ok\n".into()
        }
        "offline" => {
            crate::wifi::interrupt(Duration::from_secs(rest.parse().unwrap_or(10)));
            "ok\n".into()
        }
        "hear" => {
            let (level, share) = METER
                .lock()
                .unwrap()
                .as_ref()
                .map_or((-120.0, 0.0), |m| m.loudest());
            let quiet = QUIET.load(Ordering::Relaxed);
            format!("{level:.1} {share:.2} -{quiet}\n")
        }
        "energy" => format!("{:.9}\n", std::mem::take(&mut *ENERGY.lock().unwrap())),
        "crypto" => {
            let bytes = rest.parse().unwrap_or(80);
            let same = p4m_livekit::aes::compare(hardware);
            let times = p4m_livekit::bench::encryption(bytes);
            format!("{times}; the same as in software: {same:?}\n")
        }
        "blocks" => blocks() + "\n",
        "gaps" => {
            let (out, missed) = audio::gaps();
            format!("{out} {missed} {}\n", super::memory())
        }
        "room" => {
            ROOM.store(rest == "1", Ordering::Relaxed);
            "ok\n".into()
        }
        "pictures" => {
            let camera = CAMERA.lock().unwrap().clone();
            let report = camera.map(|c| c.report.lock().unwrap().clone());
            let drawn = VIDEO_PICTURES.load(Ordering::Relaxed);
            format!("{drawn} {}\n", report.unwrap_or_default())
        }
        "threads" => format!("{}\n", left_by_threads()),
        "profile" => {
            let (core, seconds) = rest.split_once(' ').unwrap_or((rest, "10"));
            let core = if core == "0" {
                Core::Core0
            } else {
                Core::Core1
            };
            super::profile::run(core, seconds.parse().unwrap_or(10)) + "\n"
        }
        "load" => {
            let now = Load::now();
            let last = LAST.lock().unwrap().replace(Load::now());
            last.map_or("ok".into(), |last| now.since(&last)) + "\n"
        }
        "power" => {
            use crate::board::{clock, power};
            let mut how = 0;
            unsafe { esp_idf_svc::sys::esp_wifi_get_ps(&mut how) };
            format!(
                "battery {:?} mV, chip {:?} °C, {} MHz, WiFi power saving {how}\n",
                power::battery().map_err(|e| e.code()),
                power::temperature().map_err(|e| e.code()),
                clock::clock()
            )
        }
        _ => p4m_app::commands::command(matrix, line),
    };
    write!(to, "{}\n{answer}", answer.len())
}
