use crate::codec::Encoder;
use crate::echo::Echo;
use crate::{STEP, ToVoice, VOICE_STEP};

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub bits_per_second: u32,
    /// 0 to 10, see [`Encoder::new`].
    pub complexity: u8,
    /// Percent of the packets that may get lost.
    pub loss: u8,
    pub cancel_echo: bool,
    pub suppress_noise: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            bits_per_second: 24_000,
            complexity: 5,
            loss: 10,
            cancel_echo: true,
            suppress_noise: false,
        }
    }
}

/// From the microphone to Opus packets.
pub struct Talker {
    microphone: ToVoice,
    loudspeaker: ToVoice,
    echo: Option<Echo>,
    encoder: Encoder,
    /// The first half of a packet.
    voice: [i16; 2 * VOICE_STEP],
    half: bool,
}

impl Talker {
    pub fn new(options: Options) -> Self {
        Self {
            microphone: ToVoice::default(),
            loudspeaker: ToVoice::default(),
            echo: options
                .cancel_echo
                .then(|| Echo::new(options.suppress_noise)),
            encoder: Encoder::new(options.bits_per_second, options.complexity, options.loss),
            voice: [0; 2 * VOICE_STEP],
            half: false,
        }
    }

    /// The next 10 ms of the microphone, and what the loudspeaker got at the same time.
    /// Every second call gives a packet with 20 ms.
    pub fn step(&mut self, microphone: &[i16; STEP], loudspeaker: &[i16; STEP]) -> Option<Vec<u8>> {
        self.hear(microphone, loudspeaker);
        self.packet()
    }

    /// The first part of [`Self::step`], everything up to the encoder. The result is
    /// what the others would hear without the losses of Opus.
    pub fn hear(&mut self, microphone: &[i16; STEP], loudspeaker: &[i16; STEP]) -> &[i16] {
        let mut voice = self.microphone.step(microphone.iter().copied());
        if let Some(echo) = &mut self.echo {
            let loudspeaker = self.loudspeaker.step(loudspeaker.iter().copied());
            echo.cancel(&loudspeaker, &mut voice);
        }
        let at = if self.half { VOICE_STEP } else { 0 };
        self.half = !self.half;
        let to = &mut self.voice[at..at + VOICE_STEP];
        to.copy_from_slice(&voice);
        to
    }

    /// The second part of [`Self::step`]: a packet, if there are 20 ms for it.
    pub fn packet(&mut self) -> Option<Vec<u8>> {
        if self.half {
            return None;
        }
        self.encoder.encode(&self.voice)
    }

    /// The delay between loudspeaker and microphone in milliseconds, once it is known.
    pub fn echo_delay(&self) -> Option<i32> {
        self.echo.as_ref()?.delay()
    }
}
