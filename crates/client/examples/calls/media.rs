//! Sound and picture for the calls of the shell: sends a tone and a video from a file,
//! and says what the others send.

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use p4m_client::api::{Error, Result};
use p4m_livekit::crypt::Codec;
use p4m_livekit::pc;
use p4m_livekit::run::Call;
use p4m_livekit::session::{Event, Frame, Kind, Session};
use p4m_rtc::keys::News;
use p4m_rtc::transport::Access;
use ropus::{Application, Channels, DecodeMode, Decoder, Encoder};

/// The tone we send. Chromium's made-up microphone beeps at 400 Hz.
const PITCH: f32 = 660.0;
const RATE: f32 = 48_000.0;
/// 20 ms, one packet.
const SAMPLES: usize = 960;
/// The video in the file has to be like this.
const SIZE: (u32, u32) = (336, 240);
const PICTURE: Duration = Duration::from_millis(66);

pub struct Media {
    call: Call,
    over: Arc<AtomicBool>,
}

impl Media {
    /// Sends `send.h264` of this folder if it is there, with a delimiter (AUD) before
    /// every picture. The videos of the others are written into it.
    pub fn start(access: &Access, encrypted: bool, folder: &Path) -> Result<Self> {
        let video = std::fs::read(folder.join("send.h264")).ok();
        let mut session = Session::new(&access.url, &access.token, encrypted, Instant::now());
        session.publish(Kind::Audio, (0, 0));
        if video.is_some() {
            session.publish(Kind::Video, SIZE);
        }
        let over = Arc::new(AtomicBool::new(false));
        // Which picture comes next.
        let next = Arc::new(AtomicUsize::new(0));
        let mut others = Others {
            folder: folder.into(),
            sounds: HashMap::new(),
            videos: HashMap::new(),
        };
        let (ended, wanted) = (over.clone(), next.clone());
        let call = Call::start(pc::net(), session, move |session, event| match event {
            Event::Track(track) => {
                println!("track {} of {}: {track:?}", track.id, track.identity);
                if track.kind == Kind::Video {
                    session.watch(&track.id, true);
                }
            }
            // The first picture of the file stands for itself.
            Event::KeyFrameWanted => wanted.store(0, Ordering::Relaxed),
            Event::Frame(frame) if frame.codec == Codec::Opus => others.hear(&frame),
            Event::Frame(frame) => {
                if let Err(e) = others.see(session, &frame) {
                    println!("video not written: {e}");
                }
            }
            Event::Ended(end) => {
                println!("media ended: {end:?}");
                ended.store(true, Ordering::Relaxed);
            }
            event => println!("media: {event:?}"),
        });
        let media = Self { call, over };
        media.play()?;
        if let Some(video) = video {
            media.show(&video, next);
        }
        Ok(media)
    }

    pub fn set_key(&self, news: &News) {
        let (own, index, key) = (news.own, news.index, news.key.clone());
        let identities = news.identities.clone();
        self.call.with(move |session, _| {
            if own {
                session.set_own_key(index, key.as_bytes());
                return;
            }
            for identity in &identities {
                session.set_key(identity, index, key.as_bytes());
            }
        });
    }

    pub fn leave(&self) {
        self.over.store(true, Ordering::Relaxed);
        self.call.with(|session, _| session.leave());
    }

    /// Calls `send` for each piece at its time, in a thread, until the call is over.
    fn every(&self, pause: Duration, mut send: impl FnMut(&Call, u32) + Send + 'static) {
        let (call, over) = (self.call.clone(), self.over.clone());
        std::thread::spawn(move || {
            let start = Instant::now();
            for number in 0.. {
                if over.load(Ordering::Relaxed) {
                    return;
                }
                send(&call, number);
                let next = start + pause * (number + 1);
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        });
    }

    fn play(&self) -> Result<()> {
        let encoder = Encoder::builder(RATE as u32, Channels::Mono, Application::Voip).build();
        let mut encoder = encoder.map_err(|e| Error::Internal(format!("{e:?}")))?;
        let mut packet = [0; 1500];
        self.every(Duration::from_millis(20), move |call, number| {
            let sample = |n: usize| {
                // One second is a whole number of waves.
                let n = (number as usize % 50) * SAMPLES + n;
                (n as f32 / RATE * PITCH * std::f32::consts::TAU).sin() * 0.3
            };
            let pcm: Vec<f32> = (0..SAMPLES).map(sample).collect();
            let Ok(length) = encoder.encode_float(&pcm, &mut packet) else {
                return;
            };
            let packet = packet[..length].to_vec();
            let time = Duration::from_millis(20) * number;
            call.with(move |session, now| session.send_sound(&packet, time, -13, now));
        });
        Ok(())
    }

    fn show(&self, video: &[u8], next: Arc<AtomicUsize>) {
        const DELIMITER: [u8; 5] = [0, 0, 0, 1, 9];
        let starts = video.windows(5).enumerate();
        let mut starts: Vec<usize> = starts
            .filter(|(_, w)| **w == DELIMITER)
            .map(|(at, _)| at)
            .collect();
        starts.push(video.len());
        let pictures = starts.windows(2).map(|w| video[w[0]..w[1]].to_vec());
        let pictures: Vec<Vec<u8>> = pictures.collect();
        println!("a video with {} pictures", pictures.len());
        self.every(PICTURE, move |call, number| {
            let picture = next.fetch_add(1, Ordering::Relaxed);
            let Some(picture) = pictures.get(picture % pictures.len().max(1)).cloned() else {
                return;
            };
            let time = PICTURE * number;
            call.with(move |session, now| session.send_picture(&picture, time, now));
        });
    }
}

/// What the others send.
struct Others {
    folder: PathBuf,
    sounds: HashMap<String, Sound>,
    videos: HashMap<String, Video>,
}

struct Sound {
    decoder: Decoder,
    packets: u32,
    /// Of the last second.
    pcm: Vec<f32>,
}

struct Video {
    file: File,
    frames: u32,
    start: u64,
    waiting: bool,
}

impl Others {
    /// Says once in a second what there is to hear.
    fn hear(&mut self, frame: &Frame) {
        let sound = self
            .sounds
            .entry(frame.id.clone())
            .or_insert_with(|| Sound {
                decoder: Decoder::new(RATE as u32, Channels::Mono).expect("a decoder"),
                packets: 0,
                pcm: Vec::new(),
            });
        let mut pcm = [0.0; 5760];
        match sound
            .decoder
            .decode_float(&frame.data, &mut pcm, DecodeMode::Normal)
        {
            Ok(length) => sound.pcm.extend(&pcm[..length]),
            Err(e) => println!("broken sound of {}: {e:?}", frame.id),
        }
        sound.packets += 1;
        if sound.pcm.len() >= RATE as usize {
            let (level, pitch) = loudest(&sound.pcm);
            println!(
                "sound of {}: {} packets, {level:.4} at {pitch} Hz",
                frame.id, sound.packets
            );
            sound.pcm.clear();
        }
    }

    /// Writes a file that ffmpeg can play.
    fn see(&mut self, session: &mut Session, frame: &Frame) -> std::io::Result<()> {
        if !self.videos.contains_key(&frame.id) {
            let kind = match frame.codec {
                Codec::H264 => "h264",
                _ => "ivf",
            };
            let mut file = File::create(self.folder.join(format!("{}.{kind}", frame.id)))?;
            if frame.codec == Codec::Vp8 {
                file.write_all(b"DKIF\0\0\x20\0VP80")?;
                // ffmpeg takes the size from the first picture.
                file.write_all(&[0; 4])?;
                file.write_all(&90_000_u32.to_le_bytes())?;
                file.write_all(&1_u32.to_le_bytes())?;
                file.write_all(&[0; 8])?;
            }
            let video = Video {
                file,
                frames: 0,
                start: frame.time,
                waiting: true,
            };
            self.videos.insert(frame.id.clone(), video);
        }
        let video = self.videos.get_mut(&frame.id).expect("just added");
        if frame.gap && !frame.key {
            println!("video {} has a gap", frame.id);
            session.want_key_frame(&frame.id);
            video.waiting = true;
        }
        if video.waiting && !frame.key {
            return Ok(());
        }
        video.waiting = false;
        // Written at once: a test may read the file in the meantime.
        let mut data = Vec::new();
        if frame.codec == Codec::Vp8 {
            let time = frame.time.saturating_sub(video.start);
            data.extend((frame.data.len() as u32).to_le_bytes());
            data.extend(time.to_le_bytes());
        }
        data.extend(&frame.data);
        video.file.write_all(&data)?;
        video.frames += 1;
        if video.frames.is_multiple_of(15) {
            println!(
                "video of {}: {} frames, {:?}",
                frame.id, video.frames, frame.codec
            );
        }
        Ok(())
    }
}

/// How loud the loudest 20 ms are, and their pitch. The beeps are not longer.
fn loudest(pcm: &[f32]) -> (f32, u32) {
    let level = |part: &[f32]| (part.iter().map(|s| s * s).sum::<f32>() / part.len() as f32).sqrt();
    let parts = pcm.windows(SAMPLES).step_by(SAMPLES / 4);
    let Some(part) = parts.max_by(|a, b| level(a).total_cmp(&level(b))) else {
        return (0.0, 0);
    };
    // How much of the sound is a wave of this pitch.
    let strength = |pitch: &u32| {
        let (mut sine, mut cosine) = (0.0, 0.0);
        for (n, sample) in part.iter().enumerate() {
            let angle = n as f32 / RATE * *pitch as f32 * std::f32::consts::TAU;
            sine += sample * angle.sin();
            cosine += sample * angle.cos();
        }
        sine * sine + cosine * cosine
    };
    let pitches = (100..2000).step_by(10);
    let pitch = pitches.max_by(|a, b| strength(a).total_cmp(&strength(b)));
    (level(part), pitch.unwrap_or(0))
}
