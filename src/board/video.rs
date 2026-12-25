//! The camera at work: pictures for the screen and packets for a call, in a task of its
//! own.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::task::thread::{MallocCap, ThreadSpawnConfiguration};
use esp_idf_svc::sys::*;
use log::{error, info, warn};

use super::camera::{Camera, FPS, Frame};
use super::h264::{self, Encoder, Packet};
use super::memory::DmaBuffer;
use super::ppa::{self, Picture, Ppa, Yuv};

/// The hardware does the work, so this only hands pictures around.
const STACK: usize = 16 * 1024;
/// Above drawing and the Matrix client: a late picture is a lost one.
const PRIORITY: u8 = 6;
/// The screen shows one, one waits for it, one is drawn.
const PREVIEWS: usize = 3;

pub struct Preview {
    /// Size in sixteenths of 1280x720.
    pub size: usize,
    /// Top left corner on the screen.
    pub position: (usize, usize),
    pub show: Box<dyn FnMut(Arc<Picture>) + Send>,
}

pub struct Encoding {
    /// Size in sixteenths of 1280x720. The PPA wants an even number.
    pub size: usize,
    pub bits_per_second: u32,
    pub send: Box<dyn FnMut(Packet) + Send>,
}

/// What can be changed while the camera runs.
#[derive(Default)]
pub struct Control {
    /// 0: no change.
    bits_per_second: AtomicU32,
    key_frame: AtomicBool,
    stop: AtomicBool,
}

impl Control {
    pub fn set_bitrate(&self, bits_per_second: u32) {
        self.bits_per_second
            .store(bits_per_second, Ordering::Relaxed);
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
    pub fn start(preview: Option<Preview>, encoding: Option<Encoding>) -> Result<Self, EspError> {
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
            .spawn(move || match Pipeline::new(preview, encoding) {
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
    encoding: Option<(Encoding, Encoder)>,
    /// Smaller pictures for the encoder.
    small: Option<DmaBuffer>,
    stats: Stats,
}

impl Pipeline {
    fn new(preview: Option<Preview>, encoding: Option<Encoding>) -> Result<Self, EspError> {
        let preview = preview
            .map(|preview| {
                let new = || Picture::new(preview.size, preview.position).map(Arc::new);
                let pictures = (0..PREVIEWS).map(|_| new()).collect::<Result<_, _>>()?;
                Ok::<_, EspError>((preview, pictures))
            })
            .transpose()?;
        let mut small = None;
        let encoding = encoding
            .map(|encoding| {
                let size = ppa::size(encoding.size);
                if encoding.size != 16 {
                    let mut buffer = DmaBuffer::new(size.0 * h264::lines(size.1) * 3 / 2)?;
                    // Grey, for the lines below the picture.
                    buffer.fill(128);
                    buffer.write_back();
                    small = Some(buffer);
                }
                let encoder = Encoder::new(size, FPS, encoding.bits_per_second)?;
                Ok::<_, EspError>((encoding, encoder))
            })
            .transpose()?;
        Ok(Self {
            ppa: Ppa::new()?,
            preview,
            encoding,
            small,
            stats: Stats::default(),
            camera: Camera::start()?,
        })
    }

    fn run(&mut self, control: &Control) {
        while !control.stop.load(Ordering::Relaxed) {
            let Some(frame) = self.camera.next(Duration::from_secs(1)) else {
                warn!("no picture from the camera");
                continue;
            };
            self.stats.pictures += 1;
            // An error is in the log already, and the next picture is a key frame then.
            let _ = self.encode(&frame, control);
            // Encoder and PPA at the same time would not be faster: both wait for the
            // PSRAM. When there is not enough time, the preview has to wait.
            if self.encoding.is_none() || !self.camera.is_waiting() {
                self.draw(&frame);
            }
            drop(frame);
            if let Some(line) = self.stats.line() {
                info!(
                    "camera: {line}, {} lost, {}",
                    self.camera.take_lost(),
                    self.camera.state()
                );
            }
        }
    }

    fn draw(&mut self, frame: &Frame) {
        let Some((preview, pictures)) = &mut self.preview else {
            return;
        };
        // Reading the large picture is what takes the time.
        let from = match (&self.small, &self.encoding) {
            (Some(pixels), Some((encoding, _))) if 16 * preview.size % encoding.size == 0 => {
                let (width, height) = ppa::size(encoding.size);
                Yuv {
                    pixels,
                    width,
                    height,
                }
            }
            _ => frame.into(),
        };
        let start = Instant::now();
        // If the screen is busy with all of them, it gets the next one.
        let drawn = pictures.iter_mut().find_map(|picture| {
            let result = self.ppa.draw(from, picture)?;
            Some(result.map(|()| picture.clone()))
        });
        self.stats.drawing += start.elapsed();
        if let Some(Ok(picture)) = drawn {
            self.stats.previews += 1;
            (preview.show)(picture);
        }
    }

    fn encode(&mut self, frame: &Frame, control: &Control) -> Result<(), EspError> {
        let Some((encoding, encoder)) = &mut self.encoding else {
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
        let mut shrunk = start;
        let packet = if let Some(small) = &mut self.small {
            let (width, height) = ppa::size(encoding.size);
            let size = (width, h264::lines(height));
            self.ppa.shrink(frame.into(), small, size)?;
            shrunk = Instant::now();
            encoder.encode(small, frame.time)?
        } else {
            encoder.encode(frame.pixels(), frame.time)?
        };
        self.stats.shrinking += shrunk - start;
        self.stats.encoding += shrunk.elapsed();
        self.stats.count(&packet);
        (encoding.send)(packet);
        Ok(())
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
    shrinking: Duration,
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
             {:.1} ms to shrink, {:.1} to encode, {:.1} to draw, {:.1} ms from the last line \
             to the packet ({:.1} at most)",
            old.pictures as f32 / seconds,
            old.previews as f32 / seconds,
            old.packets as f32 / seconds,
            old.bytes as f32 * 8.0 / 1000.0 / seconds,
            each(old.shrinking, old.packets),
            each(old.encoding, old.packets),
            each(old.drawing, old.previews),
            old.delay as f32 / 1000.0 / old.packets.max(1) as f32,
            old.longest as f32 / 1000.0,
        ))
    }
}
