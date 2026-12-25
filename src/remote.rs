//! Test aid (feature `remote`, never for normal use): touches from the PC and
//! pictures back, so that the screens can be tested without a finger.
//!
//! Commands are lines, on the serial console or on TCP port 4211:
//! `tap X Y`, `down X Y`, `up`, and only on TCP `shot`, which answers with the
//! 720x1280 RGB565 pixels of the glass. `get URL` tests the network.
//!
//! The camera, only on TCP; it is off again when the connection ends:
//! - `camera photo`: a line of text, then 1280x720 pixels of YUV 4:2:0 (board/camera.rs)
//! - `camera preview SIZE X Y SECONDS`: on the screen, in sixteenths of 1280x720

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use log::{info, warn};

use crate::Event;
use crate::board::camera::{Camera, FRAME_BYTES, HEIGHT, WIDTH};
use crate::board::video::{Preview, Video};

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

pub fn start_server(events: Sender<Event>) {
    std::thread::Builder::new()
        .name("remote".into())
        .stack_size(16 * 1024)
        .spawn(move || {
            if let Err(e) = serve(&events) {
                warn!("remote control: {e}");
            }
        })
        .expect("start the remote control");
}

fn serve(events: &Sender<Event>) -> std::io::Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", 4211))?;
    warn!("REMOTE CONTROL on port 4211: this is a test build");
    for stream in listener.incoming() {
        let (stream, events) = (stream?, events.clone());
        // Each its own task, so that the screen can be used while a video runs.
        std::thread::Builder::new()
            .name("remote".into())
            .stack_size(16 * 1024)
            .spawn(move || {
                if let Err(e) = answer(&stream, &events) {
                    warn!("remote control: {e}");
                }
            })?;
    }
    Ok(())
}

fn answer(mut stream: &TcpStream, events: &Sender<Event>) -> std::io::Result<()> {
    // A PC that is gone must not keep the camera on.
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    // By reference: lwIP cannot duplicate a socket for `try_clone`.
    for line in BufReader::new(stream).lines() {
        let line = line?;
        if line.trim() == "shot" {
            let (tx, rx) = channel();
            let _ = events.send(Event::Shot(tx));
            let pixels = rx.recv_timeout(Duration::from_secs(5));
            stream.write_all(&pixels.map_err(std::io::Error::other)?)?;
        } else if let Some(line) = line.strip_prefix("camera ") {
            camera(line, stream, events)?;
        } else {
            command(&line, events);
        }
    }
    Ok(())
}

fn camera(line: &str, stream: &TcpStream, events: &Sender<Event>) -> std::io::Result<()> {
    let mut words = line.split_whitespace();
    let what = words.next().unwrap_or("");
    let numbers: Vec<usize> = words.filter_map(|word| word.parse().ok()).collect();
    match (what, numbers.as_slice()) {
        ("photo", []) => photo(stream)?,
        ("preview", &[size @ 1..=16, x, y, seconds]) => preview(events, size, (x, y), seconds)?,
        _ => warn!("camera: what is {line:?}?"),
    }
    Ok(())
}

fn photo(mut stream: &TcpStream) -> std::io::Result<()> {
    let camera = Camera::start().map_err(std::io::Error::other)?;
    let mut frame = None;
    // Exposure and white balance need a moment.
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        frame = camera.next(Duration::from_secs(1));
    }
    let Some(frame) = frame else {
        return Err(std::io::Error::other("no picture"));
    };
    let state = camera.state();
    info!("camera: {state}");
    let pixels = frame.pixels()[..FRAME_BYTES].to_vec();
    drop(frame);
    drop(camera);
    writeln!(stream, "{WIDTH} {HEIGHT} {state}")?;
    stream.write_all(&pixels)
}

fn preview(
    events: &Sender<Event>,
    size: usize,
    position: (usize, usize),
    seconds: usize,
) -> std::io::Result<()> {
    let to_screen = events.clone();
    let video = Video::start(Preview {
        size,
        position,
        show: Box::new(move |picture| {
            let _ = to_screen.send(Event::Preview(Some(picture)));
        }),
    })
    .map_err(std::io::Error::other)?;
    std::thread::sleep(Duration::from_secs(seconds as u64));
    drop(video);
    let _ = events.send(Event::Preview(None));
    Ok(())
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

fn command(line: &str, events: &Sender<Event>) {
    if let Some(url) = line.strip_prefix("get ") {
        return get(url.trim());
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
