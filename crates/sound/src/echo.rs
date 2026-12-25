//! Takes what the loudspeaker plays out of what the microphone hears, with the echo
//! canceller of WebRTC (AEC3).

use sonora::config::{EchoCanceller, HighPassFilter, NoiseSuppression};
use sonora::{AudioProcessing, Config, StreamConfig};

use crate::{VOICE_RATE, VOICE_STEP};

pub struct Echo {
    processing: AudioProcessing,
}

impl Echo {
    /// `noise` also takes out constant noise.
    pub fn new(noise: bool) -> Self {
        let config = Config {
            high_pass_filter: Some(HighPassFilter::default()),
            echo_canceller: Some(EchoCanceller::default()),
            noise_suppression: noise.then(NoiseSuppression::default),
            ..Config::default()
        };
        let stream = StreamConfig::new(VOICE_RATE, 1);
        Self {
            processing: AudioProcessing::builder()
                .config(config)
                .capture_config(stream)
                .render_config(stream)
                .build(),
        }
    }

    /// Takes the echo out of `microphone`. `loudspeaker` is what was given to the
    /// loudspeaker in the same step; how long it takes until the microphone hears that
    /// is found out, up to about 400 ms.
    pub fn cancel(&mut self, loudspeaker: &[i16; VOICE_STEP], microphone: &mut [i16; VOICE_STEP]) {
        let heard = *microphone;
        let mut unused = [0; VOICE_STEP];
        let result = self
            .processing
            .process_render_i16(loudspeaker, &mut unused)
            .and_then(|()| self.processing.process_capture_i16(&heard, microphone));
        if let Err(e) = result {
            log::error!("echo canceller: {e:?}");
        }
    }

    /// The delay of the echo that was found, in milliseconds.
    pub fn delay(&self) -> Option<i32> {
        self.processing.statistics().delay_ms
    }
}
