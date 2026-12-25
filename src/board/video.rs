//! The camera at work: pictures for the screen, in a task of its own.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::task::thread::{MallocCap, ThreadSpawnConfiguration};
use esp_idf_svc::sys::*;
use log::{error, info, warn};

use super::camera::{Camera, Frame};
use super::ppa::{Picture, Ppa};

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

/// The camera is on until this is dropped.
pub struct Video {
    stop: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
}

impl Video {
    pub fn start(preview: Preview) -> Result<Self, EspError> {
        let stop = Arc::new(AtomicBool::new(false));
        let shared = stop.clone();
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
            .spawn(move || match Pipeline::new(preview) {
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
            stop,
            task: Some(task.expect("start the camera task")),
        };
        result.recv().expect("the camera task answers")?;
        Ok(video)
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if self.task.take().is_some_and(|task| task.join().is_err()) {
            error!("the camera task failed");
        }
    }
}

struct Pipeline {
    // Dropped first, so that nothing writes to the buffers any more.
    camera: Camera,
    ppa: Ppa,
    preview: Preview,
    pictures: Vec<Arc<Picture>>,
    stats: Stats,
}

impl Pipeline {
    fn new(preview: Preview) -> Result<Self, EspError> {
        let new = || Picture::new(preview.size, preview.position).map(Arc::new);
        Ok(Self {
            ppa: Ppa::new()?,
            pictures: (0..PREVIEWS).map(|_| new()).collect::<Result<_, _>>()?,
            preview,
            stats: Stats::default(),
            camera: Camera::start()?,
        })
    }

    fn run(&mut self, stop: &AtomicBool) {
        while !stop.load(Ordering::Relaxed) {
            let Some(frame) = self.camera.next(Duration::from_secs(1)) else {
                warn!("no picture from the camera");
                continue;
            };
            self.stats.pictures += 1;
            self.draw(&frame);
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
        let start = Instant::now();
        // If the screen is busy with all of them, it gets the next one.
        let drawn = self.pictures.iter_mut().find_map(|picture| {
            let result = self.ppa.draw(frame.into(), picture)?;
            Some(result.map(|()| picture.clone()))
        });
        self.stats.drawing += start.elapsed();
        if let Some(Ok(picture)) = drawn {
            self.stats.previews += 1;
            (self.preview.show)(picture);
        }
    }
}

/// Logged every few seconds.
#[derive(Default)]
struct Stats {
    since: Option<Instant>,
    pictures: u32,
    previews: u32,
    drawing: Duration,
}

impl Stats {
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
        Some(format!(
            "{:.1} pictures per second, {:.1} on the screen, {:.1} ms to draw",
            old.pictures as f32 / seconds,
            old.previews as f32 / seconds,
            old.drawing.as_secs_f32() * 1000.0 / old.previews.max(1) as f32,
        ))
    }
}
