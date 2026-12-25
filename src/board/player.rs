//! The video of another participant on its way to the screen: a task decodes it and hands
//! the pictures over, and the PPA scales and turns them when the screen is drawn.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::task::thread::{MallocCap, ThreadSpawnConfiguration};
use esp_idf_svc::sys::EspError;
use log::{error, warn};
use p4m_video::{Decoder, KeyFrameWanted, Picture};

use super::ppa::{Area, Shared};

/// The decoder needs 6 KB.
const STACK: usize = 32 * 1024;
/// Above drawing and the Matrix client, below the sound.
pub const PRIORITY: u8 = 5;
/// The screen shows one, one waits for it, one is written.
const PICTURES: usize = 3;
/// Half a second. If more are waiting, the decoder will not catch up.
const WAITING: usize = 10;
/// Even if the decoder is late, there is a new picture this often.
const SHOW_AT_LEAST: Duration = Duration::from_millis(200);
/// So often a key frame is requested until it comes.
const ASK_EVERY: Duration = Duration::from_secs(1);

/// Pictures handed to the screen, and those for which there was no time. Of all players,
/// until somebody sets them back.
pub static SHOWN: AtomicU32 = AtomicU32::new(0);
pub static LEFT_OUT: AtomicU32 = AtomicU32::new(0);

struct Frame {
    data: Vec<u8>,
    gap: bool,
}

pub struct Output {
    /// Where the pictures go, as large as they fit.
    pub area: Area,
    pub show: Box<dyn FnMut(Arc<Shared>) + Send>,
    pub want_key_frame: Box<dyn FnMut() + Send>,
}

/// Runs until this is dropped.
pub struct Player {
    frames: Option<SyncSender<Frame>>,
    waiting: Arc<AtomicU32>,
    /// A frame was left out because the decoder is too slow.
    gap: bool,
    stats: Arc<Mutex<Stats>>,
    task: Option<JoinHandle<()>>,
}

impl Player {
    pub fn start(core: Core, output: Output) -> Result<Self, EspError> {
        let (frames, inbox) = sync_channel(WAITING);
        let waiting = Arc::new(AtomicU32::new(0));
        let stats = Arc::new(Mutex::new(Stats::default()));
        let work = Work {
            decoder: Decoder::default(),
            output,
            pictures: Vec::new(),
            shown: Instant::now(),
            asked: None,
            stats: stats.clone(),
        };
        // Using the vector unit ties a task to its core anyway.
        let config = ThreadSpawnConfiguration {
            stack_size: STACK,
            priority: PRIORITY,
            pin_to_core: Some(core),
            stack_alloc_caps: MallocCap::Spiram | MallocCap::Cap8bit,
            ..Default::default()
        };
        config.set()?;
        let left = waiting.clone();
        let task = std::thread::Builder::new()
            .name("video".into())
            .stack_size(STACK)
            .spawn(move || work.run(&inbox, &left));
        ThreadSpawnConfiguration::default().set()?;
        Ok(Self {
            frames: Some(frames),
            waiting,
            gap: false,
            stats,
            task: Some(task.expect("start the video task")),
        })
    }

    /// The next frame from the network. Does not wait. `gap`: something is missing before.
    pub fn push(&mut self, data: Vec<u8>, gap: bool) {
        let Some(frames) = &self.frames else { return };
        let gap = gap || self.gap;
        self.waiting.fetch_add(1, Ordering::Relaxed);
        self.gap = match frames.try_send(Frame { data, gap }) {
            Ok(()) => false,
            Err(e) => {
                self.waiting.fetch_sub(1, Ordering::Relaxed);
                if matches!(e, TrySendError::Full(_)) && !self.gap {
                    warn!("video: the decoder is too slow");
                }
                true
            }
        };
    }

    /// What was done since the last call.
    pub fn take_stats(&self) -> Stats {
        core::mem::take(&mut self.stats.lock().unwrap())
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.frames = None;
        if self.task.take().is_some_and(|task| task.join().is_err()) {
            error!("the video task failed");
        }
    }
}

struct Work {
    decoder: Decoder,
    output: Output,
    pictures: Vec<Arc<Shared>>,
    shown: Instant,
    asked: Option<Instant>,
    stats: Arc<Mutex<Stats>>,
}

impl Work {
    fn run(mut self, inbox: &Receiver<Frame>, waiting: &AtomicU32) {
        while let Ok(frame) = inbox.recv() {
            let late = waiting.fetch_sub(1, Ordering::Relaxed) > 1;
            let start = Instant::now();
            let picture = self.decoder.decode(&frame.data, frame.gap);
            let decoding = start.elapsed();
            let mut stats = self.stats.lock().unwrap();
            stats.frames += 1;
            stats.decoding += decoding;
            stats.longest = stats.longest.max(decoding);
            match picture {
                Ok(Some(picture)) => {
                    self.asked = None;
                    if late && self.shown.elapsed() < SHOW_AT_LEAST {
                        LEFT_OUT.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    self.shown = start;
                    let start = Instant::now();
                    match copy(&picture, &mut self.pictures, self.output.area) {
                        Ok(Some(copy)) => {
                            stats.shown += 1;
                            SHOWN.fetch_add(1, Ordering::Relaxed);
                            stats.copying += start.elapsed();
                            (self.output.show)(copy);
                        }
                        // The screen is busy with all of them; it gets the next one.
                        Ok(None) => {
                            LEFT_OUT.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) => error!("video: no memory for the pictures: {e}"),
                    }
                }
                Ok(None) => {}
                Err(KeyFrameWanted) => {
                    stats.refused += 1;
                    if self.asked.is_none_or(|at| at.elapsed() >= ASK_EVERY) {
                        self.asked = Some(Instant::now());
                        (self.output.want_key_frame)();
                    }
                }
            }
        }
    }
}

/// Into memory that the PPA can read. `None` while the screen uses all pictures.
fn copy(
    picture: &Picture,
    pictures: &mut Vec<Arc<Shared>>,
    area: Area,
) -> Result<Option<Arc<Shared>>, EspError> {
    let size = (picture.width as usize & !1, picture.height as usize & !1);
    // The sender may change the size at any time.
    if pictures.first().is_none_or(|p| p.size() != size) {
        pictures.clear();
        for _ in 0..PICTURES {
            pictures.push(Arc::new(Shared::new(size, area)?));
        }
    }
    Ok(pictures.iter_mut().find_map(|shared| {
        picture.write_packed(Arc::get_mut(shared)?.pixels_mut());
        Some(shared.clone())
    }))
}

#[derive(Default)]
pub struct Stats {
    pub frames: u32,
    /// Without a key frame, or broken.
    pub refused: u32,
    pub shown: u32,
    pub decoding: Duration,
    pub longest: Duration,
    pub copying: Duration,
}

impl core::fmt::Display for Stats {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        let each = |time: Duration, count: u32| time.as_secs_f32() * 1000.0 / count.max(1) as f32;
        write!(
            f,
            "{} frames, {} refused, {} for the screen; {:.1} ms to decode, {:.1} at most, {:.1} to copy",
            self.frames,
            self.refused,
            self.shown,
            each(self.decoding, self.frames),
            self.longest.as_secs_f32() * 1000.0,
            each(self.copying, self.shown),
        )
    }
}
