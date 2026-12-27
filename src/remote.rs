//! Test aid (feature `remote`, never for normal use): touches from the PC and
//! pictures back, so that the screens can be tested without a finger.
//!
//! Commands are lines, on the serial console or on TCP port 4211:
//! `tap X Y`, `down X Y`, `up`, `button` (the one for the sleep), `finger X Y` (after 4 s a
//! touch that the controller itself reports, see `pretended`), and only on TCP `shot`,
//! which answers with the 720x1280 RGB565 pixels of the glass. `get URL` and `echo URL` (a
//! websocket) test the network. `audio ...` is in src/remote/sound.rs, `call ...` in
//! src/remote/calls.rs, `video ...` in src/remote/video.rs.
//!
//! The camera, only on TCP; it is off again when the connection ends:
//! - `camera photo WIDTH`: a line of text, then the pixels of YUV 4:2:0 (board/camera.rs)
//!   as the sensor sees them: on their side. WIDTH is 640 or 1280, see `Mode`
//! - `camera pictures WIDTH COUNT`: the same with pictures in a row, as the encoder gets
//!   them: upright, 352x640
//! - `camera video SIZE KBITS PREVIEW X Y SECONDS FPS WIDTH`: sizes in sixteenths of
//!   720x1280, 0 for none; SIZE is 4, 8, 12 or 16, PREVIEW up to 9 (the height of the
//!   screen); WIDTH 0: as in a call; answers with records, see `Record`
//! - `camera bitrate KBITS`, `camera rate FPS`, `camera key`: change that video, from
//!   another connection

pub mod calls;
mod profile;
mod sound;
mod video;

use p4m_core::channel::{RecvTimeoutError, Sender, channel};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use esp_idf_svc::sys::EspError;
use log::{info, warn};

use p4m_app::matrix::Matrix;
use p4m_core::qr::Reader;

use crate::Event;
use crate::board::camera::{Camera, EXPOSURE_AFTER, FPS, Frame, Mode};
use crate::board::h264::Packet;
use crate::board::load::Load;
use crate::board::memory::DmaBuffer;
use crate::board::ppa::{self, Ppa};
use crate::board::video::{Control, Encoding, Preview, Video};
use crate::codes::{READER, copy_grey};

pub fn start_console(events: Sender<Event>) {
    std::thread::Builder::new()
        .name("console".into())
        .stack_size(16 * 1024)
        .spawn(move || {
            let mut line = Vec::new();
            loop {
                let mut byte = 0_u8;
                let n = unsafe { esp_idf_svc::sys::read(0, (&raw mut byte).cast(), 1) };
                if n != 1 {
                    std::thread::sleep(Duration::from_millis(20));
                } else if byte == b'\n' || byte == b'\r' {
                    command(&String::from_utf8_lossy(&line), &events);
                    line.clear();
                } else if line.len() < 80 {
                    line.push(byte);
                }
            }
        })
        .expect("start the console task");
}

pub fn start_server(events: Sender<Event>, matrix: Matrix) {
    std::thread::Builder::new()
        .name("remote".into())
        .stack_size(16 * 1024)
        .spawn(move || {
            if let Err(e) = serve(&events, &matrix) {
                warn!("remote control: {e}");
            }
        })
        .expect("start the remote control");
}

fn serve(events: &Sender<Event>, matrix: &Matrix) -> std::io::Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", 4211))?;
    warn!("REMOTE CONTROL on port 4211: this is a test build");
    for stream in listener.incoming() {
        let (stream, events, matrix) = (stream?, events.clone(), matrix.clone());
        // Each its own task, so that the screen can be used while a video runs.
        std::thread::Builder::new()
            .name("remote".into())
            .stack_size(16 * 1024)
            .spawn(move || {
                if let Err(e) = answer(&stream, &events, &matrix) {
                    warn!("remote control: {e}");
                }
            })?;
    }
    Ok(())
}

fn answer(mut stream: &TcpStream, events: &Sender<Event>, matrix: &Matrix) -> std::io::Result<()> {
    // A PC that is gone must not keep the camera on.
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    // By reference: lwIP cannot duplicate a socket for `try_clone`.
    let mut from = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if from.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let line = line.trim_end();
        if line.trim() == "shot" {
            let (tx, rx) = channel();
            let _ = events.send(Event::Shot(tx));
            let pixels = rx.recv_timeout(Duration::from_secs(5));
            stream.write_all(&pixels.map_err(std::io::Error::other)?)?;
        } else if let Some(line) = line.strip_prefix("camera ") {
            camera(line, stream, events)?;
        } else if let Some(what) = line.strip_prefix("audio ") {
            sound::command(what, &mut stream)?;
        } else if let Some(what) = line.strip_prefix("video ") {
            video::command(what, &mut from, stream, events)?;
        } else if let Some(size) = line.strip_prefix("code ") {
            code(size, &mut from, stream)?;
        } else if let Some(what) = line.strip_prefix("call ") {
            calls::command(what, matrix, &mut stream)?;
        } else {
            command(line, events);
        }
    }
}

/// `code WIDTH HEIGHT`, then the brightness of each pixel: reads the QR codes in a picture
/// like one of the camera.
fn code(size: &str, from: &mut impl Read, mut to: &TcpStream) -> std::io::Result<()> {
    let numbers: Vec<usize> = size.split(' ').filter_map(|n| n.parse().ok()).collect();
    let &[width, height] = numbers.as_slice() else {
        return Err(std::io::Error::other("which size?"));
    };
    if width * height > 1 << 20 {
        return Err(std::io::Error::other("too large"));
    }
    let mut pixels = vec![0; width * height];
    from.read_exact(&mut pixels)?;
    let reader = READER.spawn(move || {
        let mut reader = Reader::new(width, height);
        let start = Instant::now();
        let texts = reader.read(&pixels);
        let (time, stack) = (start.elapsed(), crate::tasks::unused_stack());
        format!(
            "{texts:?} after {time:?}, {} KB of stack unused",
            stack / 1024
        )
    });
    let text = reader?.join().unwrap_or_else(|_| "it failed".into());
    writeln!(to, "text {}", text.len())?;
    to.write_all(text.as_bytes())
}

/// Tests that show videos without a call.
static SHOWS: AtomicU32 = AtomicU32::new(0);

pub fn shows_videos() -> bool {
    SHOWS.load(Ordering::Relaxed) > 0
}

/// Videos are shown as long as this exists.
struct Shows;

impl Shows {
    fn new() -> Self {
        SHOWS.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for Shows {
    fn drop(&mut self) {
        SHOWS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The video that runs.
static VIDEO: Mutex<Option<Arc<Control>>> = Mutex::new(None);

fn camera(line: &str, stream: &TcpStream, events: &Sender<Event>) -> std::io::Result<()> {
    let mut words = line.split_whitespace();
    let what = words.next().unwrap_or("");
    let numbers: Vec<usize> = words.filter_map(|word| word.parse().ok()).collect();
    let running = VIDEO.lock().unwrap().clone();
    match (what, numbers.as_slice()) {
        ("photo", &[width]) if running.is_none() => photo(stream, mode(width))?,
        ("grey", []) if running.is_none() => grey(stream)?,
        ("pictures", &[width, count @ 1..=20]) if running.is_none() => {
            pictures(stream, mode(width), count)?
        }
        ("video", &[size, kbits, preview, x, y, seconds, fps, width]) => {
            let _shows = Shows::new();
            let mode = (width > 0).then(|| mode(width));
            let start = |preview, encoding| Video::start(preview, encoding, fps as u32, mode);
            let result = video(
                stream,
                events,
                (size, kbits),
                (preview, x, y),
                seconds,
                start,
            );
            *VIDEO.lock().unwrap() = None;
            let _ = events.send(Event::Preview(None));
            result?;
        }
        ("bitrate", &[kbits]) => running.iter().for_each(|c| {
            info!("camera: {kbits} kbit/s from now on");
            c.set_bitrate(kbits as u32 * 1000);
        }),
        ("rate", &[fps]) => running.iter().for_each(|c| {
            info!("camera: {fps} pictures per second from now on");
            c.set_rate(fps as u32);
        }),
        ("key", []) => running.iter().for_each(|c| {
            info!("camera: key frame, please");
            c.request_key_frame();
        }),
        _ => warn!("camera: not now, or what is {line:?}?"),
    }
    Ok(())
}

fn mode(width: usize) -> Mode {
    if width <= Mode::Small.width() {
        Mode::Small
    } else {
        Mode::Large
    }
}

fn settled(mode: Mode) -> std::io::Result<(Camera, Frame)> {
    let camera = Camera::start(mode, FPS).map_err(std::io::Error::other)?;
    let mut frame = None;
    // Exposure and white balance need a moment.
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        frame = camera.next(Duration::from_secs(1));
    }
    let frame = frame.ok_or_else(|| std::io::Error::other("no picture"))?;
    Ok((camera, frame))
}

fn photo(mut stream: &TcpStream, mode: Mode) -> std::io::Result<()> {
    let (camera, frame) = settled(mode)?;
    let state = camera.state();
    info!("camera: {state}");
    frame.pixels().forget_cached();
    let pixels = frame.pixels()[..mode.bytes()].to_vec();
    drop(frame);
    drop(camera);
    writeln!(stream, "{} {} {state}", mode.width(), mode.height())?;
    stream.write_all(&pixels)
}

/// What the reader of QR codes gets: the brightness of all pixels, first with the
/// automatics of the camera, then with the exposure for the middle.
fn grey(mut stream: &TcpStream) -> std::io::Result<()> {
    let mode = Mode::Large;
    let (camera, mut frame) = settled(mode)?;
    let mut grey = Vec::with_capacity(mode.width() * mode.height());
    let mut send = |frame: &Frame, how: String| {
        copy_grey(frame, &mut grey);
        let (width, height, state) = (mode.width(), mode.height(), camera.state());
        writeln!(stream, "{width} {height} {how}, {state}")?;
        stream.write_all(&grey)
    };
    send(&frame, "automatic".into())?;
    let mut steps = 0;
    while steps < 20 && camera.expose_for_the_middle(&frame).unwrap_or(false) {
        steps += 1;
        for _ in 0..EXPOSURE_AFTER {
            let next = camera.next(Duration::from_secs(1));
            frame = next.ok_or_else(|| std::io::Error::other("no picture"))?;
        }
    }
    send(&frame, format!("for the middle after {steps} steps"))
}

fn pictures(mut stream: &TcpStream, mode: Mode, count: usize) -> std::io::Result<()> {
    const SIZE: usize = 8;
    let (width, height) = ppa::video_size(SIZE);
    let ppa = Ppa::new().map_err(std::io::Error::other)?;
    let new = || DmaBuffer::new(width * height * 3 / 2);
    let mut all = (0..count)
        .map(|_| new())
        .collect::<Result<Vec<_>, _>>()
        .map_err(std::io::Error::other)?;
    let (camera, first) = settled(mode)?;
    drop(first);
    for upright in &mut all {
        let frame = camera.next(Duration::from_secs(1));
        let frame = frame.ok_or_else(|| std::io::Error::other("no picture"))?;
        ppa.turn((frame.pixels(), mode), upright, SIZE)
            .map_err(std::io::Error::other)?;
    }
    let state = camera.state();
    drop(camera);
    writeln!(stream, "{width} {height} {state}")?;
    all.iter()
        .try_for_each(|upright| stream.write_all(&upright[..width * height * 3 / 2]))
}

/// What the PC gets from a video: 16 bytes (kind, 1 for a key frame, two unused; then
/// little endian the length, when the picture was taken and how long it took to encode,
/// both in microseconds) and the content.
enum Record {
    /// 'V'
    Video(Packet),
    /// 'T': measured values
    Text(String),
    /// 'E'
    End,
}

impl Record {
    fn send(&self, mut stream: &TcpStream) -> std::io::Result<()> {
        let (kind, key, content, captured, delay) = match self {
            Self::Video(packet) => (
                b'V',
                packet.key,
                packet.data.as_slice(),
                packet.captured as u32,
                (packet.encoded - packet.captured) as u32,
            ),
            Self::Text(text) => (b'T', false, text.as_bytes(), 0, 0),
            Self::End => (b'E', false, &[][..], 0, 0),
        };
        let mut head = vec![kind, key.into(), 0, 0];
        for number in [content.len() as u32, captured, delay] {
            head.extend(number.to_le_bytes());
        }
        stream.write_all(&head)?;
        stream.write_all(content)
    }
}

fn video(
    stream: &TcpStream,
    events: &Sender<Event>,
    (size, kbits): (usize, usize),
    (preview, x, y): (usize, usize, usize),
    seconds: usize,
    start: impl FnOnce(Option<Preview>, Option<Encoding>) -> Result<Video, EspError>,
) -> std::io::Result<()> {
    let possible = matches!(size, 0 | 4 | 8 | 12 | 16) && preview <= 9;
    if VIDEO.lock().unwrap().is_some() || !possible {
        return Err(std::io::Error::other("not now or not this size"));
    }
    // A second of video. When the network is slower, packets are left out until the next
    // key frame, as in a call.
    let (packets, inbox) = sync_channel(30);
    let control: Arc<Mutex<Option<Arc<Control>>>> = Arc::default();
    let encoding = (size > 0).then(|| {
        let control = control.clone();
        let mut broken = false;
        Encoding {
            size,
            bits_per_second: kbits as u32 * 1000,
            send: Box::new(move |packet: Packet| {
                if broken && !packet.key {
                    return;
                }
                broken = matches!(packets.try_send(packet), Err(TrySendError::Full(_)));
                if broken {
                    warn!("camera: the network is too slow");
                    if let Some(control) = control.lock().unwrap().as_ref() {
                        control.request_key_frame();
                    }
                }
            }),
        }
    });
    let screen = (preview > 0).then(|| {
        let events = events.clone();
        Preview {
            size: preview,
            position: (x, y),
            spot: false,
            show: Box::new(move |picture| {
                let _ = events.send(Event::Preview(Some(picture)));
            }),
        }
    });
    // Only before and after, because it holds up everything for a moment, and that makes a
    // flash in the picture.
    let load = Load::now();
    let mut measured = Instant::now();
    let video = start(screen, encoding).map_err(std::io::Error::other)?;
    *control.lock().unwrap() = Some(video.control.clone());
    *VIDEO.lock().unwrap() = Some(video.control.clone());

    let end = Instant::now() + Duration::from_secs(seconds as u64);
    while Instant::now() < end {
        match inbox.recv_timeout(Duration::from_millis(200)) {
            Ok(packet) => Record::Video(packet).send(stream)?,
            Err(RecvTimeoutError::Timeout) => {}
            // No encoder.
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(Duration::from_millis(200)),
        }
        if measured.elapsed() > Duration::from_secs(10) {
            measured = Instant::now();
            Record::Text(memory()).send(stream)?;
        }
    }
    let line = Load::now().since(&load);
    info!("load: {line}; {}", memory());
    Record::Text(line).send(stream)?;
    Record::Text(video.control.report.lock().unwrap().clone()).send(stream)?;
    drop(video);
    Record::End.send(stream)
}

fn memory() -> String {
    use esp_idf_svc::sys::*;
    let kb = |bytes| bytes / 1024;
    unsafe {
        format!(
            "internal {} KB free, least {}, largest piece {}; PSRAM {} KB free, least {}",
            kb(heap_caps_get_free_size(MALLOC_CAP_INTERNAL)),
            kb(heap_caps_get_minimum_free_size(MALLOC_CAP_INTERNAL)),
            kb(heap_caps_get_largest_free_block(MALLOC_CAP_INTERNAL)),
            kb(heap_caps_get_free_size(MALLOC_CAP_SPIRAM)),
            kb(heap_caps_get_minimum_free_size(MALLOC_CAP_SPIRAM)),
        )
    }
}

/// Fetch a page twice with the client's HTTP, to test certificates, redirections
/// and connections that are used again. The result is in the log.
fn get(url: &str) {
    use p4m_client::api::Http;
    let http = crate::http::EspHttp::default();
    for _ in 0..2 {
        let Ok(request) = http::Request::get(url).body(Vec::new()) else {
            return warn!("get: {url} is not an address");
        };
        let start = std::time::Instant::now();
        let result = http.send(request, Duration::from_secs(15));
        let result = result.map(|r| (r.status().as_u16(), r.body().len()));
        info!("get {url}: {result:?} after {:?}", start.elapsed());
    }
}

/// Have a server send a text back over a websocket, to test that of LiveKit.
fn echo(url: &str) {
    let url = url.to_string();
    let test = move || {
        let start = Instant::now();
        let result = p4m_livekit::run::echo(&crate::net::EspNet, &url);
        info!("echo {url}: {result:?} after {:?}", start.elapsed());
    };
    p4m_livekit::run::Net::spawn(
        &crate::net::EspNet,
        p4m_livekit::run::Kind::Websocket,
        Box::new(test),
    );
}

fn command(line: &str, events: &Sender<Event>) {
    if let Some(url) = line.strip_prefix("get ") {
        return get(url.trim());
    }
    if let Some(url) = line.strip_prefix("echo ") {
        return echo(url.trim());
    }
    let mut words = line.split_whitespace();
    let what = words.next().unwrap_or("");
    let mut number = || words.next()?.parse::<u16>().ok();
    match (what, number(), number()) {
        ("tap", Some(x), Some(y)) => {
            info!("tap at {x}, {y}");
            let _ = events.send(Event::Touch(Some((x, y))));
            std::thread::sleep(Duration::from_millis(60));
            let _ = events.send(Event::Touch(None));
            std::thread::sleep(Duration::from_millis(60));
        }
        ("down", Some(x), Some(y)) => {
            let _ = events.send(Event::Touch(Some((x, y))));
        }
        ("finger", Some(x), Some(y)) => {
            // Right after a nap, so that the report comes in the middle of the next one.
            std::thread::sleep(Duration::from_secs(4));
            crate::board::touch::pretended::touch(x, y);
        }
        ("button", ..) => {
            let _ = events.send(Event::Button);
        }
        ("up", ..) => {
            let _ = events.send(Event::Touch(None));
        }
        ("sound", Some(hz), _) => {
            if let Err(e) = measure_sound(hz.into()) {
                warn!("sound: {e}");
            }
        }
        _ => {}
    }
}

/// Play a tone and log how loud each microphone hears it, compared to silence.
fn measure_sound(hz: u32) -> Result<(), esp_idf_svc::sys::EspError> {
    use crate::board::audio::{RATE, audio, tone};
    let Some(audio) = audio() else {
        warn!("sound: no audio");
        return Ok(());
    };
    // Half a second, left and right.
    let mut heard = vec![0i16; RATE as usize];
    audio.listen(true)?;
    let mut measure = |what: &str| {
        // What is in the buffers is old, and the microphones need a moment.
        audio.record(&mut heard)?;
        audio.record(&mut heard)?;
        for (channel, name) in ["1", "2"].iter().enumerate() {
            let samples = || heard.iter().skip(channel).step_by(2);
            let count = samples().count() as f32;
            let (mut all, mut sine, mut cosine) = (0.0f32, 0.0f32, 0.0f32);
            for (i, &sample) in samples().enumerate() {
                let sample = f32::from(sample) / 32768.0;
                let turn = (i as u32 * hz % RATE) as f32 / RATE as f32;
                let (s, c) = (turn * std::f32::consts::TAU).sin_cos();
                all += sample * sample;
                sine += sample * s;
                cosine += sample * c;
            }
            let all = 10.0 * (all / count).max(1e-12).log10();
            let part = (sine.hypot(cosine) * std::f32::consts::SQRT_2 / count).max(1e-6);
            let part = 20.0 * part.log10();
            info!("sound: {what}, microphone {name}: {all:.1} dB, at {hz} Hz {part:.1} dB");
        }
        Ok::<_, esp_idf_svc::sys::EspError>(())
    };
    let result = measure("silence").and_then(|_| {
        audio.amplifier(true);
        let player = std::thread::spawn(move || audio.play(&tone(hz, 1300, 0.3)));
        let result = measure("tone");
        let played = player.join().unwrap_or(Ok(()));
        audio.drain();
        audio.amplifier(false);
        result.and(played)
    });
    audio.listen(false)?;
    result
}
