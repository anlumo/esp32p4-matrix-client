//! What the app needs from the PC: network, tasks, and made-up sound for calls.

use p4m_core::channel::Sender;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use p4m_app::calls::{Camera, Hearing, Late, Picture, Player, Speaking};
use p4m_app::matrix::{Host, Update};
use p4m_client::api::Http;
use p4m_livekit::crypt::Codec;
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
    pub camera: Arc<MadeUpCamera>,
    /// Pictures of others that arrived as they were sent.
    pub seen: Arc<AtomicU32>,
    /// There is not enough time for everything.
    pub busy: AtomicBool,
    start: Instant,
}

/// What the tests want to know about the camera.
#[derive(Default)]
pub struct MadeUpCamera {
    pub on: AtomicBool,
    /// How often it was switched on.
    pub starts: AtomicU32,
    pub broken: AtomicBool,
    /// Pictures per second.
    pub rate: AtomicU32,
    key_frame: AtomicBool,
}

impl PcHost {
    pub fn new(updates: Sender<Update>, voice: u32, other: u32) -> Arc<Self> {
        Arc::new(Self {
            updates: Mutex::new(updates),
            voice,
            meter: Arc::new(Mutex::new(Meter::new(other))),
            rings: AtomicBool::new(false),
            camera: Default::default(),
            seen: Default::default(),
            busy: AtomicBool::new(false),
            start: Instant::now(),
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

    fn camera(&self, mut send: Box<dyn FnMut(Picture) + Send>) -> Result<Box<dyn Camera>, String> {
        let camera = self.camera.clone();
        if camera.broken.load(Ordering::Relaxed) {
            return Err("it is broken".into());
        }
        assert!(!camera.on.swap(true, Ordering::Relaxed), "on twice");
        camera.starts.fetch_add(1, Ordering::Relaxed);
        camera.key_frame.store(true, Ordering::Relaxed);
        camera.rate.store(15, Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        let (stopped, start) = (stop.clone(), self.start);
        let task = std::thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                let key = camera.key_frame.swap(false, Ordering::Relaxed);
                send(Picture {
                    data: picture(key),
                    time: start.elapsed(),
                });
                std::thread::sleep(Duration::from_secs(1) / camera.rate.load(Ordering::Relaxed));
            }
            camera.on.store(false, Ordering::Relaxed);
        });
        Ok(Box::new(Running {
            camera: self.camera.clone(),
            stop,
            task: Some(task),
        }))
    }

    fn late(&self) -> Late {
        let busy = self.busy.load(Ordering::Relaxed);
        Late {
            gaps: if busy { 100 } else { 0 },
            pictures: busy,
        }
    }

    fn plays(&self, _: Codec) -> bool {
        true
    }

    fn player(&self, want_key_frame: Box<dyn FnMut() + Send>) -> Option<Box<dyn Player>> {
        Some(Box::new(Watching {
            seen: self.seen.clone(),
            broken: true,
            want_key_frame,
        }))
    }
}

/// The end of every made-up picture.
const CONTENT: [u8; 200] = [0x5A; 200];

/// Looks like H.264, with the settings of a real encoder, but nobody can decode it.
fn picture(key: bool) -> Vec<u8> {
    const SETTINGS: [u8; 19] = [
        0, 0, 0, 1, 0x67, 0x42, 0x00, 0x0a, 0xf8, 0x41, 0xa2, 0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80,
    ];
    let (settings, kind) = if key {
        (&SETTINGS[..], 0x65)
    } else {
        (&[][..], 0x41)
    };
    [settings, &[0, 0, 0, 1, kind, 0x88, 0x80], &CONTENT].concat()
}

struct Running {
    camera: Arc<MadeUpCamera>,
    stop: Arc<AtomicBool>,
    task: Option<std::thread::JoinHandle<()>>,
}

impl Camera for Running {
    fn set_bitrate(&self, _: u32) {}

    fn set_rate(&self, pictures: u32) {
        self.camera.rate.store(pictures, Ordering::Relaxed);
    }

    fn request_key_frame(&self) {
        self.camera.key_frame.store(true, Ordering::Relaxed);
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.task.take().unwrap().join().unwrap();
    }
}

struct Watching {
    seen: Arc<AtomicU32>,
    /// As a decoder, it needs a picture that stands for itself after a gap.
    broken: bool,
    want_key_frame: Box<dyn FnMut() + Send>,
}

impl Player for Watching {
    fn push(&mut self, data: Vec<u8>, gap: bool) {
        let key = data.get(4) == Some(&0x67);
        self.broken = (self.broken || gap) && !key;
        if self.broken {
            (self.want_key_frame)();
        } else if data.ends_with(&CONTENT) {
            self.seen.fetch_add(1, Ordering::Relaxed);
        }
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
