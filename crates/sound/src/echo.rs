//! Takes what the loudspeaker plays out of what the microphone hears, with the echo
//! canceller of WebRTC (AEC3).

use sonora::config::{EchoCanceller, EchoCanceller3Config, HighPassFilter, NoiseSuppression};
use sonora::{AudioProcessing, Config, StreamConfig};

use crate::{VOICE_RATE, VOICE_STEP};

pub struct Echo {
    processing: Box<AudioProcessing>,
    delay: i32,
}

impl Echo {
    /// `delay` says after how many milliseconds the microphone hears what is given to the
    /// loudspeaker. It may be 20 ms too little, but not too much. `noise` also takes
    /// out constant noise.
    pub fn new(delay: i32, noise: bool) -> Self {
        // Searching for the delay would take four fifths of the time. On the board it is
        // always the same, because both directions have one clock.
        let mut tuning = EchoCanceller3Config::default();
        tuning.delay.use_external_delay_estimator = true;
        // 40 ms of echo instead of 52: recordings of the board sound the same, and it is
        // a tenth faster.
        let filter = &mut tuning.filter;
        filter.refined.length_blocks = 10;
        filter.refined_initial.length_blocks = 10;
        filter.coarse.length_blocks = 10;
        filter.coarse_initial.length_blocks = 10;
        let config = Config {
            high_pass_filter: Some(HighPassFilter::default()),
            echo_canceller: Some(EchoCanceller::default()),
            noise_suppression: noise.then(NoiseSuppression::default),
            ..Config::default()
        };
        let stream = StreamConfig::new(VOICE_RATE, 1);
        let processing = AudioProcessing::builder()
            .config(config)
            .echo_canceller3_config(tuning)
            .capture_config(stream)
            .render_config(stream)
            .build();
        Self {
            processing: Box::new(processing),
            delay,
        }
    }

    /// Takes the echo out of `microphone`. `loudspeaker` is what was given to the
    /// loudspeaker in the same step.
    pub fn cancel(&mut self, loudspeaker: &[i16; VOICE_STEP], microphone: &mut [i16; VOICE_STEP]) {
        let heard = *microphone;
        let mut unused = [0; VOICE_STEP];
        let result = self
            .processing
            .process_render_i16(loudspeaker, &mut unused)
            .and_then(|()| self.processing.set_stream_delay_ms(self.delay))
            .and_then(|()| self.processing.process_capture_i16(&heard, microphone));
        if let Err(e) = result {
            log::error!("echo canceller: {e:?}");
        }
    }
}
