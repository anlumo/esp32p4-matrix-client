//! The camera at work: pictures for the screen and packets for a call, in a task of its
//! own.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::task::thread::{MallocCap, ThreadSpawnConfiguration};
use esp_idf_svc::sys::*;
use log::{error, info, warn};

use super::camera::{Camera, FPS, Frame, LEAST_FPS, Mode};
use super::h264::{Encoder, Packet};
use super::memory::DmaBuffer;
use super::ppa::{self, Picture, Ppa};

/// The hardware does the work, so this only hands pictures around.
const STACK: usize = 16 * 1024;
/// Above drawing and the Matrix client: a late picture is a lost one.
const PRIORITY: u8 = 6;
/// The screen shows one, one waits for it, one is drawn.
const PREVIEWS: usize = 3;
/// So often the encoder is told how many pictures it really gets.
const COUNT_FOR: Duration = Duration::from_secs(2);
/// When there is not enough time for everything, the preview still moves this often.
const PREVIEW_AT_LEAST: Duration = Duration::from_millis(100);

pub struct Preview {
    /// Size in sixteenths of 720x1280.
    pub size: usize,
    /// Top left corner on the screen.
    pub position: (usize, usize),
    pub show: Box<dyn FnMut(Arc<Picture>) + Send>,
}

pub struct Encoding {
    /// Size in sixteenths, see [`ppa::video_size`].
    pub size: usize,
    pub bits_per_second: u32,
    pub send: Box<dyn FnMut(Packet) + Send>,
}

/// What can be changed while the camera runs.
#[derive(Default)]
pub struct Control {
    /// 0: no change.
    bits_per_second: AtomicU32,
    /// 0: no change.
    fps: AtomicU32,
    key_frame: AtomicBool,
    stop: AtomicBool,
    /// How the last seconds went.
    pub report: Mutex<String>,
}

impl Control {
    pub fn set_bitrate(&self, bits_per_second: u32) {
        self.bits_per_second
            .store(bits_per_second, Ordering::Relaxed);
    }

    /// Pictures per second for encoder and preview, from [`LEAST_FPS`] to [`FPS`].
    pub fn set_rate(&self, fps: u32) {
        let fps = fps.clamp(LEAST_FPS, FPS);
        self.fps.store(fps, Ordering::Relaxed);
    }

    pub fn request_key_frame(&self) {
        self.key_frame.store(true, Ordering::Relaxed);
    }
}

/// The camera is on until this is dropped.
pub struct Video {
    pub control: Arc<Control>,
    task: Option<JoinHandle<()>>,
}

impl Video {
    /// `mode`: for tests, otherwise the smallest that is enough.
    pub fn start(
        preview: Option<Preview>,
        encoding: Option<Encoding>,
        fps: u32,
        mode: Option<Mode>,
    ) -> Result<Self, EspError> {
        let small = encoding.as_ref().is_none_or(|encoding| encoding.size <= 8);
        let fps = fps.clamp(LEAST_FPS, FPS);
        let mode = mode.unwrap_or(if small { Mode::Small } else { Mode::Large });
        let control = Arc::new(Control::default());
        let shared = control.clone();
        let config = ThreadSpawnConfiguration {
            stack_size: STACK,
            priority: PRIORITY,
            pin_to_core: Some(Core::Core1),
            stack_alloc_caps: MallocCap::Spiram | MallocCap::Cap8bit,
            ..Default::default()
        };
        config.set()?;
        let (started, result) = std::sync::mpsc::channel();
        let task = std::thread::Builder::new()
            .name("camera".into())
            .stack_size(STACK)
            .spawn(move || match Pipeline::new((mode, fps), preview, encoding) {
                Ok(mut pipeline) => {
                    let _ = started.send(Ok(()));
                    pipeline.run(&shared);
                }
                Err(e) => {
                    let _ = started.send(Err(e));
                }
            });
        ThreadSpawnConfiguration::default().set()?;
        let video = Self {
            control,
            task: Some(task.expect("start the camera task")),
        };
        result.recv().expect("the camera task answers")?;
        Ok(video)
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        self.control.stop.store(true, Ordering::Relaxed);
        if self.task.take().is_some_and(|task| task.join().is_err()) {
            error!("the camera task failed");
        }
    }
}

struct Pipeline {
    // Dropped first, so that nothing writes to the buffers any more.
    camera: Camera,
    ppa: Ppa,
    preview: Option<(Preview, Vec<Arc<Picture>>)>,
    /// The last one is the upright picture for the encoder.
    encoding: Option<(Encoding, Encoder, DmaBuffer)>,
    last_preview: Instant,
    rate: Rate,
    stats: Stats,
}

impl Pipeline {
    fn new(
        (mode, fps): (Mode, u32),
        preview: Option<Preview>,
        encoding: Option<Encoding>,
    ) -> Result<Self, EspError> {
        let preview = preview
            .map(|preview| {
                let new = || Picture::new(preview.size, preview.position).map(Arc::new);
                let pictures = (0..PREVIEWS).map(|_| new()).collect::<Result<_, _>>()?;
                Ok::<_, EspError>((preview, pictures))
            })
            .transpose()?;
        let encoding = encoding
            .map(|encoding| {
                let (width, height) = ppa::video_size(encoding.size);
                let upright = DmaBuffer::new(width * height * 3 / 2)?;
                let encoder = Encoder::new((width, height), fps, encoding.bits_per_second)?;
                Ok::<_, EspError>((encoding, encoder, upright))
            })
            .transpose()?;
        Ok(Self {
            ppa: Ppa::new()?,
            preview,
            encoding,
            last_preview: Instant::now(),
            rate: Rate::new(fps),
            stats: Stats::default(),
            camera: Camera::start(mode, fps)?,
        })
    }

    fn run(&mut self, control: &Control) {
        while !control.stop.load(Ordering::Relaxed) {
            let fps = control.fps.swap(0, Ordering::Relaxed);
            if fps != 0 && self.camera.set_rate(fps).is_ok() {
                self.set_encoder_rate(fps);
            }
            let Some(frame) = self.camera.next(Duration::from_secs(1)) else {
                warn!("no picture from the camera");
                continue;
            };
            self.stats.pictures += 1;
            // An error is in the log already, and the next picture is a key frame then.
            let _ = self.encode(&frame, control);
            // Encoder and PPA at the same time are hardly faster, because both wait for the
            // PSRAM, and every picture would be under way for twice as long.
            if self.encoding.is_none()
                || !self.camera.is_waiting()
                || self.last_preview.elapsed() >= PREVIEW_AT_LEAST
            {
                self.draw(&frame);
            }
            drop(frame);
            if let Some(line) = self.stats.line() {
                let (lost, state) = (self.camera.take_lost(), self.camera.state());
                let line = format!("{line}, {lost} lost, {state}");
                info!("camera: {line}");
                *control.report.lock().unwrap() = line;
            }
        }
    }

    fn set_encoder_rate(&mut self, fps: u32) {
        self.rate = Rate::new(fps);
        if let Some((_, encoder, _)) = &mut self.encoding {
            // An error is in the log.
            let _ = encoder.set_rate(fps);
        }
    }

    fn draw(&mut self, frame: &Frame) {
        let Some((preview, pictures)) = &mut self.preview else {
            return;
        };
        let start = Instant::now();
        self.last_preview = start;
        // If the screen is busy with all of them, it gets the next one.
        let drawn = pictures.iter_mut().find_map(|picture| {
            let result = self.ppa.draw((frame.pixels(), frame.mode()), picture)?;
            Some(result.map(|()| picture.clone()))
        });
        self.stats.drawing += start.elapsed();
        if let Some(Ok(picture)) = drawn {
            self.stats.previews += 1;
            (preview.show)(picture);
        }
    }

    fn encode(&mut self, frame: &Frame, control: &Control) -> Result<(), EspError> {
        let Some((encoding, encoder, upright)) = &mut self.encoding else {
            return Ok(());
        };
        let bits_per_second = control.bits_per_second.swap(0, Ordering::Relaxed);
        if bits_per_second != 0 {
            encoder.set_bitrate(bits_per_second)?;
        }
        if control.key_frame.swap(false, Ordering::Relaxed) {
            encoder.request_key_frame()?;
        }
        let start = Instant::now();
        let raw = (frame.pixels(), frame.mode());
        self.ppa.turn(raw, upright, encoding.size)?;
        let turned = Instant::now();
        let packet = encoder.encode(upright, frame.time)?;
        self.stats.turning += turned - start;
        self.stats.encoding += turned.elapsed();
        self.stats.count(&packet);
        (encoding.send)(packet);
        if let Some(fps) = self.rate.count() {
            self.set_encoder_rate(fps);
        }
        Ok(())
    }
}

/// The rate that the encoder counts on when it divides the bits.
struct Rate {
    told: u32,
    /// The first picture that is not counted any more.
    since: Option<Instant>,
    pictures: u32,
}

impl Rate {
    fn new(told: u32) -> Self {
        Self {
            told,
            since: None,
            pictures: 0,
        }
    }

    /// One more picture. The real rate, if it is another one.
    fn count(&mut self) -> Option<u32> {
        let Some(since) = self.since else {
            self.since = Some(Instant::now());
            return None;
        };
        self.pictures += 1;
        let time = since.elapsed();
        if time < COUNT_FOR {
            return None;
        }
        let real = (self.pictures as f32 / time.as_secs_f32()).round() as u32;
        *self = Self::new(self.told);
        (real.abs_diff(self.told) > 1).then_some(real.max(1))
    }
}

/// Logged every few seconds.
#[derive(Default)]
struct Stats {
    since: Option<Instant>,
    pictures: u32,
    previews: u32,
    packets: u32,
    bytes: usize,
    turning: Duration,
    encoding: Duration,
    drawing: Duration,
    delay: i64,
    longest: i64,
}

impl Stats {
    fn count(&mut self, packet: &Packet) {
        let delay = packet.encoded - packet.captured;
        self.packets += 1;
        self.bytes += packet.data.len();
        self.delay += delay;
        self.longest = self.longest.max(delay);
    }

    fn line(&mut self) -> Option<String> {
        let period = self.since.get_or_insert_with(Instant::now).elapsed();
        if period < Duration::from_secs(10) {
            return None;
        }
        let new = Self {
            since: Some(Instant::now()),
            ..Self::default()
        };
        let old = core::mem::replace(self, new);
        let seconds = period.as_secs_f32();
        let each = |time: Duration, count: u32| time.as_secs_f32() * 1000.0 / count.max(1) as f32;
        Some(format!(
            "{:.1} pictures per second, {:.1} on the screen, {:.1} encoded, {:.0} kbit/s, \
             {:.1} ms to turn, {:.1} to encode, {:.1} to draw, {:.1} ms from the last line \
             to the packet ({:.1} at most)",
            old.pictures as f32 / seconds,
            old.previews as f32 / seconds,
            old.packets as f32 / seconds,
            old.bytes as f32 * 8.0 / 1000.0 / seconds,
            each(old.turning, old.packets),
            each(old.encoding, old.packets),
            each(old.drawing, old.previews),
            old.delay as f32 / 1000.0 / old.packets.max(1) as f32,
            old.longest as f32 / 1000.0,
        ))
    }
}
