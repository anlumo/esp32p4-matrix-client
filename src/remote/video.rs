//! Tests of the video of the others: `video ...` on TCP port 4211, used by
//! tools/remote.py. Only `play` can switch the camera on.
//!
//! - `video load BYTES`, then that many bytes: a VP8 stream in an IVF file
//! - `video bench CORE`: decodes it as fast as it can; how long the frames take, and a
//!   checksum of all pictures
//! - `video ppa`: how long the jobs of the PPA take, one after the other
//! - `video play CORE X Y W H SECONDS OWN CAMERA`: shows it in that part of the screen, at
//!   its own speed, again and again. If OWN is not 0, there is also what our side of a
//!   call does, that often per second: a picture is drawn as preview and encoded. CAMERA
//!   is the width of the camera's pictures, 640 or 1280, or 0 for coloured bars instead of
//!   the room.
//!
//! Answers are a line with the kind and the length in bytes, then the bytes.

use p4m_core::channel::Sender;
use std::io::{self, BufRead, Write};
use std::sync::atomic::{AtomicU32, Ordering};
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
use crate::board::display::{PANEL_H, PANEL_W};
use crate::board::load::Load;
use crate::board::memory::DmaBuffer;
use crate::board::ov5647::Sensor;
use crate::board::player::{Output, Player};
use crate::board::ppa::{self, Area, Ppa, Shared};
use crate::board::video::{Encoding, Preview, Video};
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
        ("ppa", []) => measure_ppa(),
        ("play", &[core, x, y, w, h, seconds, own, camera]) => {
            let area = Area { x, y, w, h };
            let _shows = super::Shows::new();
            let seconds = Duration::from_secs(seconds as u64);
            let result = play(
                core_number(core),
                area,
                seconds,
                (own as u32, camera),
                events,
            );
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
    (own, camera): (u32, usize),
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
    let own = (own > 0)
        .then(|| own_side(events, own, camera))
        .transpose()?;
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
        let report = own.control.report.lock().unwrap();
        text += &format!("our side, the last 10 s: {report}\n");
    }
    drop(player);
    info!("video: {text}");
    Ok(text)
}

/// What our side does in a call.
fn own_side(events: &Sender<Event>, fps: u32, camera: usize) -> Result<Video> {
    let events = events.clone();
    let preview = Preview {
        size: 4,
        position: (1080, 20),
        spot: false,
        show: Box::new(move |picture| {
            let _ = events.send(Event::Preview(Some(picture)));
        }),
    };
    let encoding = Encoding {
        size: 8,
        bits_per_second: 600_000,
        send: Box::new(drop),
    };
    let video = Video::start(
        Some(preview),
        Some(encoding),
        fps,
        Some(super::mode(camera)),
    )?;
    if camera == 0 {
        Sensor::find()?.show_bars()?;
    }
    Ok(video)
}

/// Alone, so what a job really takes; in a call they wait for each other and the PSRAM.
fn measure_ppa() -> Result<String> {
    const TIMES: u32 = 50;
    const SIZE: usize = 8;
    let mut text = String::new();
    let mut measure = |what: &str, job: &mut dyn FnMut() -> Result<()>| {
        let start = Instant::now();
        for _ in 0..TIMES {
            job()?;
        }
        let each = start.elapsed().as_secs_f32() * 1000.0 / TIMES as f32;
        text += &format!("{each:5.2} ms {what}\n");
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    };
    let ppa = Ppa::new()?;
    let (width, height) = ppa::video_size(SIZE);
    let mut upright = DmaBuffer::new(width * height * 3 / 2)?;
    let mut glass = DmaBuffer::new(PANEL_W * PANEL_H * 2)?;
    // SAFETY: aligned, and any bits are a pixel.
    let glass = unsafe { glass.align_to_mut::<u16>().1 };
    let small = Area {
        x: 1080,
        y: 20,
        w: 180,
        h: 320,
    };
    for mode in [Mode::Large, Mode::Small] {
        let raw = DmaBuffer::new(mode.bytes())?;
        let from = mode.width();
        measure(&format!("upright from {from}"), &mut || {
            Ok(ppa.turn((&raw, mode), &mut upright, SIZE)?)
        })?;
        measure(&format!("preview from {from}"), &mut || {
            Ok(ppa.preview((&raw, mode), &small, glass)?)
        })?;
    }
    let area = Area {
        x: 0,
        y: 0,
        w: 960,
        h: 540,
    };
    let shared = Shared::new((320, 180), area)?;
    measure("others, 320x180 to 960x540", &mut || {
        Ok(ppa.show(&shared, glass)?)
    })?;
    Ok(text)
}
