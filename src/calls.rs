//! The sound of calls: the loudspeaker and the microphones for as long as a call takes,
//! and the ringing.

use std::sync::atomic::{AtomicBool, Ordering};

use esp_idf_svc::hal::cpu::Core;
use log::{error, info};
use p4m_app::calls::{Hearing, Speaking};
use p4m_sound::echo::Echo;
use p4m_sound::tones::{Tone, Tones};
use p4m_sound::{Ear, STEP};

use crate::board::audio::{self, ECHO_DELAY, audio, spawn_call};
use crate::tasks::{MEDIA, Task, unused_stack};

/// Counts [`audio::gaps`] in steps of 10 ms.
#[derive(Default)]
struct Gaps {
    steps: u32,
    first: (u32, u32),
    last: (u32, u32),
}

impl Gaps {
    /// Steps until the buffers are filled.
    const START: u32 = 10;

    fn step(&mut self) {
        let now = audio::gaps();
        self.steps += 1;
        if self.steps <= Self::START {
            (self.first, self.last) = (now, now);
        }
        // Not more often than once a second, or the log makes the next gap.
        if self.steps.is_multiple_of(100) && now != self.last {
            let (out, missed) = (now.0 - self.last.0, now.1 - self.last.1);
            let second = self.steps / 100;
            info!("gaps in second {second} of the call: {out} out, {missed} in");
            self.last = now;
        }
    }

    fn count(&self) -> (u32, u32) {
        (self.last.0 - self.first.0, self.last.1 - self.first.1)
    }
}

/// Runs until the call is over.
pub fn converse(mut hearing: Hearing, mut speaking: Speaking) {
    let work = move || {
        let Some(audio) = audio() else {
            return error!("a call without sound");
        };
        let mut ear = Ear::new(Some(Echo::new(ECHO_DELAY, false)));
        // Without the start and the end, where the buffers are empty on purpose.
        let mut gaps = Gaps::default();
        let result = audio.call(
            &mut ear,
            |play| {
                let goes_on = hearing.step(play);
                gaps.step();
                #[cfg(feature = "remote")]
                crate::remote::calls::heard(play);
                goes_on
            },
            move |voice| {
                #[cfg(feature = "remote")]
                let voice = &crate::remote::calls::voice(voice);
                speaking.step(voice);
            },
        );
        let (out, missed) = gaps.count();
        match result {
            Ok(late) => info!(
                "sound of the call: gaps {out} out, {missed} in, {late} late; {} bytes of stack unused",
                unused_stack()
            ),
            Err(e) => error!("sound of the call: {e}"),
        }
    };
    if let Err(e) = spawn_call(work) {
        error!("no task for a call: {e}");
    }
}

/// Begin or stop to ring, with the volume of the loudspeaker.
pub fn ring(on: bool) {
    static RINGS: AtomicBool = AtomicBool::new(false);
    if RINGS.swap(on, Ordering::Relaxed) || !on {
        return;
    }
    let work = || {
        let Some(audio) = audio() else { return };
        let mut tones = Tones::default();
        let result = audio.play_while(|out: &mut [i16; STEP]| {
            tones.step(Tone::Ring, out);
            RINGS.load(Ordering::Relaxed)
        });
        if let Err(e) = result {
            error!("ringing: {e}");
        }
    };
    let task = Task {
        name: "ring",
        stack: 16 * 1024,
        priority: MEDIA,
        core: Some(Core::Core1),
    };
    if let Err(e) = task.spawn(work) {
        error!("no task to ring: {e}");
    }
}
