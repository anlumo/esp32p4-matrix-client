//! Tests of the video of the others: `video ...` on TCP port 4211, used by
//! tools/remote.py. The camera stays off.
//!
//! - `video load BYTES`, then that many bytes: a VP8 stream in an IVF file
//! - `video bench CORE`: decodes it as fast as it can; how long the frames take, and a
//!   checksum of all pictures
//! - `video play CORE X Y W H SECONDS OWN`: shows it in that part of the screen, at its
//!   own speed, again and again. If OWN is not 0, there is also what our side of a call
//!   does, that often per second: a test picture in the place of the camera is drawn as
//!   preview and encoded.
//!
//! Answers are a line with the kind and the length in bytes, then the bytes.

use std::io::{self, BufRead, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::task::thread::{MallocCap, ThreadSpawnConfiguration};
use esp_idf_svc::sys::*;
use log::info;
use p4m_video::Decoder;
use p4m_video::ivf::IvfReader;

use crate::Event;
use crate::board::camera::Mode;
use crate::board::h264::Encoder;
use crate::board::load::Load;
use crate::board::memory::{DmaBuffer, write_back};
use crate::board::player::{Output, Player};
use crate::board::ppa::{self, Area, Picture, Ppa};
use crate::screen::VIDEO_PICTURES;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

static STREAM: Mutex<Option<Arc<Vec<u8>>>> = Mutex::new(None);

pub fn command(
    what: &str,
    from: &mut impl BufRead,
    mut to: impl Write,
    events: &Sender<Event>,
) -> io::Result<()> {
    let mut words = what.split_whitespace();
    let what = words.next().unwrap_or("");
    let numbers: Vec<usize> = words.filter_map(|word| word.parse().ok()).collect();
    let result = match (what, numbers.as_slice()) {
        ("load", &[bytes]) if bytes < 8 << 20 => {
            let mut data = vec![0; bytes];
            from.read_exact(&mut data)?;
            *STREAM.lock().unwrap() = Some(Arc::new(data));
            Ok("loaded\n".into())
        }
        ("bench", &[core]) => in_task(core_number(core), bench),
        ("play", &[core, x, y, w, h, seconds, own]) => {
            let area = Area { x, y, w, h };
            let seconds = Duration::from_secs(seconds as u64);
            let result = play(core_number(core), area, seconds, own as u32, events);
            let _ = events.send(Event::Shared(None));
            let _ = events.send(Event::Preview(None));
            result
        }
        _ => Err("unknown command".into()),
    };
    let text = result.unwrap_or_else(|e| format!("error: {e}\n"));
    writeln!(to, "text {}", text.len())?;
    to.write_all(text.as_bytes())
}

fn core_number(number: usize) -> Core {
    if number == 0 {
        Core::Core0
    } else {
        Core::Core1
    }
}

fn stream() -> Result<Arc<Vec<u8>>> {
    Ok(STREAM.lock().unwrap().clone().ok_or("no stream")?)
}

/// Runs `work` in a task like that of the player.
fn in_task<T: Send + 'static>(
    core: Core,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    const STACK: usize = 32 * 1024;
    ThreadSpawnConfiguration {
        stack_size: STACK,
        priority: 5,
        pin_to_core: Some(core),
        stack_alloc_caps: MallocCap::Spiram | MallocCap::Cap8bit,
        ..Default::default()
    }
    .set()?;
    let task = std::thread::Builder::new().stack_size(STACK).spawn(work);
    ThreadSpawnConfiguration::default().set()?;
    task?.join().map_err(|_| "panic")?
}

fn bench() -> Result<String> {
    let stream = stream()?;
    let (mut times, mut packing) = (Vec::new(), Duration::ZERO);
    let (mut sum, mut size) = (0_u32, (0, 0));
    let mut decoder = Decoder::default();
    let mut packed = DmaBuffer::new(1280 * 720 * 3 / 2)?;
    for (i, frame) in IvfReader::new(&stream)?.enumerate() {
        let frame = frame?;
        let start = Instant::now();
        let picture = decoder.decode(frame.data, false);
        times.push(start.elapsed().as_micros() as u32);
        if let Some(picture) = picture.map_err(|_| "a broken frame")? {
            size = (picture.width, picture.height);
            let bytes = (picture.width * picture.height * 3 / 2) as usize;
            let start = Instant::now();
            picture.write_packed(&mut packed[..bytes]);
            packing += start.elapsed();
            sum = unsafe { esp_rom_crc32_le(sum, packed.as_ptr(), bytes as u32) };
        }
        // The watchdog wants the idle task to run now and then.
        if i % 10 == 0 {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    let first = times.remove(0);
    times.sort();
    let count = times.len().max(1);
    let ms = |us: u32| us as f32 / 1000.0;
    Ok(format!(
        "{}x{}, {} pictures: key frame {:.1} ms, others {:.1}, 95 % below {:.1}, at most {:.1}; \
         {:.1} to pack; checksum {sum:08x}; {} bytes of the stack left\n",
        size.0,
        size.1,
        count + 1,
        ms(first),
        ms(times.iter().sum::<u32>() / count as u32),
        ms(times.get(count * 95 / 100).copied().unwrap_or(0)),
        ms(times.last().copied().unwrap_or(0)),
        packing.as_secs_f32() * 1000.0 / (count + 1) as f32,
        unsafe { uxTaskGetStackHighWaterMark(core::ptr::null_mut()) },
    ))
}

fn play(
    core: Core,
    area: Area,
    time: Duration,
    own: u32,
    events: &Sender<Event>,
) -> Result<String> {
    let stream = stream()?;
    let mut text = format!("before: {}\n", super::memory());
    let screen = events.clone();
    let asked = Arc::new(AtomicU32::new(0));
    let count = asked.clone();
    let mut player = Player::start(
        core,
        Output {
            area,
            show: Box::new(move |picture| {
                let _ = screen.send(Event::Shared(Some(picture)));
            }),
            want_key_frame: Box::new(move || {
                count.fetch_add(1, Ordering::Relaxed);
            }),
        },
    )?;
    let own = (own > 0).then(|| OwnSide::start(events, own)).transpose()?;
    let load = Load::now();
    let drawn = VIDEO_PICTURES.load(Ordering::Relaxed);
    let start = Instant::now();
    let mut round = start;
    while start.elapsed() < time {
        let reader = IvfReader::new(&stream)?;
        let (numerator, denominator) = reader.header().timebase;
        let unit = numerator as f32 / denominator.max(1) as f32;
        let (mut first, mut due) = (None, Duration::ZERO);
        for frame in reader {
            let frame = frame?;
            let first = *first.get_or_insert(frame.timestamp);
            due = Duration::from_secs_f32(frame.timestamp.saturating_sub(first) as f32 * unit);
            std::thread::sleep(due.saturating_sub(round.elapsed()));
            player.push(frame.data.to_vec(), false);
            if start.elapsed() >= time {
                break;
            }
        }
        round += due + Duration::from_millis(50);
        std::thread::sleep(round.saturating_duration_since(Instant::now()));
    }
    let seconds = start.elapsed().as_secs_f32();
    let load = Load::now().since(&load);
    let stats = player.take_stats();
    text += &format!(
        "{seconds:.0} s, {:.1} frames and {:.1} new pictures on the glass per second\n{stats}\n\
         {} key frames requested\n",
        stats.frames as f32 / seconds,
        (VIDEO_PICTURES.load(Ordering::Relaxed) - drawn) as f32 / seconds,
        asked.load(Ordering::Relaxed),
    );
    text += &format!("load: {load}\nwhile it ran: {}\n", super::memory());
    if let Some(own) = own {
        text += &own.stop()?;
    }
    drop(player);
    info!("video: {text}");
    Ok(text)
}

/// What our camera causes in a call, without the camera.
struct OwnSide {
    stop: Arc<AtomicBool>,
    task: std::thread::JoinHandle<Result<String>>,
}

impl OwnSide {
    fn start(events: &Sender<Event>, fps: u32) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (events, done) = (events.clone(), stop.clone());
        let task = std::thread::Builder::new()
            .stack_size(16 * 1024)
            .spawn(move || in_task(Core::Core1, move || own_side(&events, fps, &done)))?;
        Ok(Self { stop, task })
    }

    fn stop(self) -> Result<String> {
        self.stop.store(true, Ordering::Relaxed);
        self.task.join().map_err(|_| "panic")?
    }
}

/// As the camera's.
const MODE: Mode = Mode::Large;
const WIDTH: usize = MODE.width();
const HEIGHT: usize = MODE.height();

/// Colours with a square that moves, on its side as the camera's pictures are.
struct TestPicture(DmaBuffer);

impl TestPicture {
    const SQUARE: usize = 128;

    fn new() -> Result<Self> {
        let mut new = Self(DmaBuffer::new(WIDTH * HEIGHT * 3 / 2)?);
        for y in 0..HEIGHT {
            new.draw(0..WIDTH, y, false);
        }
        new.0.write_back();
        Ok(new)
    }

    fn draw(&mut self, columns: core::ops::Range<usize>, y: usize, square: bool) {
        let row = WIDTH * 3 / 2;
        for x in columns.step_by(2) {
            let chroma = if y % 2 == 0 {
                x * 160 / WIDTH
            } else {
                y * 160 / HEIGHT
            };
            let light = 40 + (x / 4 + y / 4) % 150;
            let light = if square { 230 } else { light } as u8;
            let to = y * row + x / 2 * 3;
            self.0[to..to + 3].copy_from_slice(&[48 + chroma as u8, light, light]);
        }
    }

    fn next(&mut self, number: usize) {
        let place = |number: usize| number * 8 % (WIDTH - Self::SQUARE);
        for (number, square) in [(number, false), (number + 1, true)] {
            let x = place(number);
            for y in 300..300 + Self::SQUARE {
                self.draw(x..x + Self::SQUARE, y, square);
            }
        }
        let row = WIDTH * 3 / 2;
        write_back(&self.0[300 * row..(300 + Self::SQUARE) * row]);
    }
}

/// As board/video.rs: a preview of 180x320, and 352x640 for the others.
fn own_side(events: &Sender<Event>, fps: u32, stop: &AtomicBool) -> Result<String> {
    const SIZE: usize = 8;
    let (width, height) = ppa::video_size(SIZE);
    let mut picture = TestPicture::new()?;
    let mut upright = DmaBuffer::new(width * height * 3 / 2)?;
    let mut encoder = Encoder::new((width, height), fps, 600_000)?;
    let ppa = Ppa::new()?;
    let mut previews = Vec::new();
    for _ in 0..3 {
        previews.push(Arc::new(Picture::new(4, (1080, 20))?));
    }
    let (start, mut bytes, mut shown, mut count) = (Instant::now(), 0, 0, 0);
    let mut last_preview = start;
    let mut number = 0;
    let (mut turning, mut encoding, mut drawing) = Default::default();
    while !stop.load(Ordering::Relaxed) {
        let period = Duration::from_secs(1) / fps;
        let now = start.elapsed();
        // One picture may wait, older ones are lost, as with the camera.
        number = (number + 1).max((now.as_micros() / period.as_micros()) as u32);
        std::thread::sleep((period * number).saturating_sub(now));
        picture.next(count);
        let mut begin = Instant::now();
        let mut measure = |sum: &mut Duration| {
            *sum += begin.elapsed();
            begin = Instant::now();
        };
        ppa.turn((&picture.0, MODE), &mut upright, SIZE)?;
        measure(&mut turning);
        bytes += encoder.encode(&upright, 0)?.data.len();
        measure(&mut encoding);
        let late = start.elapsed() > period * (number + 1);
        // The preview comes second, as in board/video.rs.
        if !late || last_preview.elapsed() > Duration::from_millis(100) {
            last_preview = Instant::now();
            let drawn = previews.iter_mut().find_map(|preview| {
                Some(
                    ppa.draw((&picture.0, MODE), preview)?
                        .map(|()| preview.clone()),
                )
            });
            if let Some(preview) = drawn {
                shown += 1;
                let _ = events.send(Event::Preview(Some(preview?)));
                measure(&mut drawing);
            }
        }
        count += 1;
    }
    let seconds = start.elapsed().as_secs_f32();
    Ok(format!(
        "our side: {:.1} pictures per second encoded with {width}x{height}, {:.0} kbit/s, \
         {:.1} previews; {:.1} ms to turn, {:.1} to encode, {:.1} for a preview\n",
        count as f32 / seconds,
        bytes as f32 * 8.0 / 1000.0 / seconds,
        shown as f32 / seconds,
        turning.as_secs_f32() * 1000.0 / count as f32,
        encoding.as_secs_f32() * 1000.0 / count as f32,
        drawing.as_secs_f32() * 1000.0 / shown.max(1) as f32,
    ))
}
