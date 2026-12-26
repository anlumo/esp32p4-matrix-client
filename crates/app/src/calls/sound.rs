//! The sound of a call between the connection and the host, which has the loudspeaker
//! and the microphones.

use p4m_core::channel::{Receiver, Sender, channel};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use p4m_livekit::crypt::Codec;
use p4m_livekit::session::Frame;
use p4m_sound::tones::{Tone, Tones};
use p4m_sound::{Listener, STEP, Stats, Talker, VOICE_STEP, level};

/// 20 ms, what one packet of [`Talker`] has.
const PACKET: Duration = Duration::from_millis(20);
/// The statistics are brought up to date so often, in steps of 10 ms.
const COUNT: u32 = 100;

pub(super) enum Input {
    /// When it arrived, by [`Pipe::now`].
    Frame(Frame, i64),
    /// This track is gone.
    Gone(String),
}

/// The side of the call. It never waits.
pub(super) struct Pipe {
    start: Instant,
    inputs: Sender<Input>,
    tone: Mutex<Tone>,
    end: Mutex<Option<Instant>>,
    stats: Mutex<Vec<Stats>>,
    /// Dropped with [`Hearing`], which the call waits for.
    playing: Mutex<Option<Sender<()>>>,
}

impl Pipe {
    /// The receivers are for [`Hearing`], and for waiting until that is over.
    pub fn new(start: Instant) -> (Arc<Self>, Receiver<Input>, Receiver<()>) {
        let (inputs, sounds) = channel();
        let (playing, played) = channel();
        let pipe = Self {
            start,
            inputs,
            tone: Default::default(),
            end: Default::default(),
            stats: Default::default(),
            playing: Mutex::new(Some(playing)),
        };
        (Arc::new(pipe), sounds, played)
    }

    /// Milliseconds since the call began.
    pub fn now(&self) -> i64 {
        self.start.elapsed().as_millis() as i64
    }

    pub fn push(&self, input: Input) {
        let _ = self.inputs.send(input);
    }

    pub fn set_tone(&self, tone: Tone) {
        *self.tone.lock().unwrap() = tone;
    }

    /// No sound any more after this time.
    pub fn close(&self, after: Duration) {
        *self.end.lock().unwrap() = Some(Instant::now() + after);
    }

    pub fn stats(&self) -> Vec<Stats> {
        self.stats.lock().unwrap().clone()
    }
}

/// What is to be heard. The host calls [`Self::step`] every 10 ms until it returns `false`
/// and drops it then.
pub struct Hearing {
    pipe: Arc<Pipe>,
    sounds: Receiver<Input>,
    listeners: BTreeMap<String, Listener>,
    tones: Tones,
    steps: u32,
    _playing: Option<Sender<()>>,
}

impl Hearing {
    pub(super) fn new(pipe: Arc<Pipe>, sounds: Receiver<Input>) -> Self {
        let playing = pipe.playing.lock().unwrap().take();
        Self {
            pipe,
            sounds,
            listeners: BTreeMap::new(),
            tones: Tones::default(),
            steps: 0,
            _playing: playing,
        }
    }

    /// Fill the next 10 ms for the loudspeaker.
    pub fn step(&mut self, play: &mut [i16; STEP]) -> bool {
        play.fill(0);
        while let Ok(input) = self.sounds.try_recv() {
            match input {
                Input::Frame(frame, at) if frame.codec == Codec::Opus => {
                    let listener = self.listeners.entry(frame.id).or_default();
                    listener.push(frame.sequence, frame.time as u32, frame.data, at);
                }
                Input::Frame(..) => {}
                Input::Gone(id) => {
                    self.listeners.remove(&id);
                }
            }
        }
        let tone = *self.pipe.tone.lock().unwrap();
        let end = *self.pipe.end.lock().unwrap();
        let now = self.pipe.now();
        // After the end there is only the tone.
        if end.is_none() {
            for listener in self.listeners.values_mut() {
                listener.step(play, now);
            }
        }
        self.tones.step(tone, play);
        self.steps += 1;
        if self.steps.is_multiple_of(COUNT) {
            let stats = self.listeners.values().map(Listener::stats).collect();
            *self.pipe.stats.lock().unwrap() = stats;
        }
        end.is_none_or(|end| Instant::now() < end)
    }
}

type Send20Ms = Box<dyn FnMut(Vec<u8>, Duration, i8) + Send>;

/// What we say. The host calls [`Self::step`] with every 10 ms of our voice.
pub struct Speaking {
    talker: Talker,
    /// Takes a packet, when it begins and how loud it is.
    send: Send20Ms,
    time: Duration,
}

impl Speaking {
    pub(super) fn new(send: Send20Ms) -> Self {
        Self {
            talker: Talker::default(),
            send,
            time: Duration::ZERO,
        }
    }

    pub fn step(&mut self, voice: &[i16; VOICE_STEP]) {
        if let Some(packet) = self.talker.step(voice) {
            let level = level(voice).clamp(-127.0, 0.0) as i8;
            (self.send)(packet, self.time, level);
            self.time += PACKET;
        }
    }
}
