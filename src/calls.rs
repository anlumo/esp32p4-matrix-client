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

/// Runs until the call is over.
pub fn converse(mut hearing: Hearing, mut speaking: Speaking) {
    let work = move || {
        let Some(audio) = audio() else {
            return error!("a call without sound");
        };
        let mut ear = Ear::new(Some(Echo::new(ECHO_DELAY, false)));
        let before = audio::gaps();
        let result = audio.call(
            &mut ear,
            move |play| {
                let goes_on = hearing.step(play);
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
        let gaps = audio::gaps();
        match result {
            Ok(late) => info!(
                "sound of the call: gaps {} out, {} in, {late} late; {} bytes of stack unused",
                gaps.0 - before.0,
                gaps.1 - before.1,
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
        core: Core::Core1,
    };
    if let Err(e) = task.spawn(work) {
        error!("no task to ring: {e}");
    }
}
