use crate::codec::Encoder;
use crate::echo::Echo;
use crate::{STEP, ToVoice, VOICE_STEP};

/// From the microphone to our voice.
pub struct Ear {
    microphone: ToVoice,
    loudspeaker: ToVoice,
    echo: Option<Echo>,
}

impl Ear {
    /// Without an [`Echo`], the others hear themselves.
    pub fn new(echo: Option<Echo>) -> Self {
        Self {
            microphone: ToVoice::default(),
            loudspeaker: ToVoice::default(),
            echo,
        }
    }

    /// The next 10 ms of the microphone, and what the loudspeaker got at the same time.
    pub fn step(
        &mut self,
        microphone: &[i16; STEP],
        loudspeaker: &[i16; STEP],
    ) -> [i16; VOICE_STEP] {
        let mut voice = self.microphone.step(microphone);
        if let Some(echo) = &mut self.echo {
            echo.cancel(&self.loudspeaker.step(loudspeaker), &mut voice);
        }
        voice
    }
}

/// From our voice to Opus packets.
#[derive(Default)]
pub struct Talker {
    encoder: Encoder,
    /// The first half of a packet.
    first: Option<[i16; VOICE_STEP]>,
}

impl Talker {
    pub fn new(encoder: Encoder) -> Self {
        Self {
            encoder,
            first: None,
        }
    }

    /// The next 10 ms from [`Ear`]. Every second call gives a packet with 20 ms.
    pub fn step(&mut self, voice: &[i16; VOICE_STEP]) -> Option<Vec<u8>> {
        let Some(first) = self.first.take() else {
            self.first = Some(*voice);
            return None;
        };
        let mut both = [0; 2 * VOICE_STEP];
        both[..VOICE_STEP].copy_from_slice(&first);
        both[VOICE_STEP..].copy_from_slice(voice);
        self.encoder.encode(&both)
    }
}
