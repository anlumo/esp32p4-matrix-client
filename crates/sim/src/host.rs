//! What the app needs from the PC: network, tasks, and made-up sound for calls.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use p4m_app::calls::{Hearing, Speaking};
use p4m_app::matrix::{Host, Update};
use p4m_client::api::Http;
use p4m_livekit::run::Net;
use p4m_sound::meter::Meter;
use p4m_sound::{STEP, VOICE_RATE};

const STEP_TIME: Duration = Duration::from_millis(10);

pub struct PcHost {
    updates: Mutex<Sender<Update>>,
    /// Hz of the tone that our microphone hears.
    voice: u32,
    /// Listens to what is played, for the tone of the other side.
    pub meter: Arc<Mutex<Meter>>,
    pub rings: AtomicBool,
}

impl PcHost {
    pub fn new(updates: Sender<Update>, voice: u32, other: u32) -> Arc<Self> {
        Arc::new(Self {
            updates: Mutex::new(updates),
            voice,
            meter: Arc::new(Mutex::new(Meter::new(other))),
            rings: AtomicBool::new(false),
        })
    }

    /// Whether the tone of the other side is what is played.
    pub fn hears(&self) -> bool {
        let (level, share) = self.meter.lock().unwrap().loudest();
        level > -40.0 && share > 0.8
    }
}

impl Host for PcHost {
    fn http(&self) -> Arc<dyn Http> {
        p4m_client::pc::http()
    }

    fn spawn(&self, name: &'static str, work: Box<dyn FnOnce() + Send>) {
        let thread = std::thread::Builder::new().name(name.into());
        thread.spawn(work).unwrap();
    }

    fn report(&self, update: Update) {
        let _ = self.updates.lock().unwrap().send(update);
    }

    fn net(&self) -> Arc<dyn Net> {
        p4m_livekit::pc::net()
    }

    fn converse(&self, mut hearing: Hearing, mut speaking: Speaking) {
        let (meter, pitch) = (self.meter.clone(), self.voice);
        let work = move || {
            let start = Instant::now();
            for step in 0.. {
                let mut play = [0; STEP];
                if !hearing.step(&mut play) {
                    return;
                }
                meter.lock().unwrap().step(&play);
                let sample = |i: usize| {
                    let turn = (step as usize * 160 + i) as u32 * pitch % VOICE_RATE;
                    let turn = turn as f32 / VOICE_RATE as f32;
                    ((turn * std::f32::consts::TAU).sin() * 6000.0) as i16
                };
                speaking.step(&std::array::from_fn(sample));
                let next = start + STEP_TIME * (step + 1);
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        };
        std::thread::spawn(work);
    }

    fn ring(&self, on: bool) {
        self.rings.store(on, Ordering::Relaxed);
    }
}

/// Prints what our crates log, with the time and the thread.
struct Log(Instant);

impl log::Log for Log {
    fn enabled(&self, about: &log::Metadata) -> bool {
        about.target().starts_with("p4m_")
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let (time, thread) = (self.0.elapsed().as_secs_f32(), std::thread::current());
            let name = thread.name().unwrap_or("");
            println!("{time:8.3} {name}: {}: {}", record.target(), record.args());
        }
    }

    fn flush(&self) {}
}

pub fn start_log() {
    if log::set_logger(Box::leak(Box::new(Log(Instant::now())))).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
}
