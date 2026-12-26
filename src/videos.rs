//! The videos of a call: our camera, and the picture of somebody else. Both lie on top of
//! what Slint draws.

use p4m_core::channel::Sender;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys::{esp_timer_get_time, ulTaskGetIdleRunTimeCounterForCore};
use log::{error, info};
use p4m_app::calls::{self, Late, MOST_BITS, Picture};

use crate::Event;
use crate::board::audio;
use crate::board::h264::Packet;
use crate::board::player::{self, Output, Player};
use crate::board::ppa::Area;
use crate::board::video::{Encoding, Preview, Video};

/// Where they are on the screen: `Places` in crates/ui/ui/call.slint.
const OTHER: Area = Area {
    x: 0,
    y: 16,
    w: 960,
    h: 540,
};
const OWN: (usize, usize) = (1030, 92);
/// In sixteenths of 720x1280: 180x320 on the screen, and 352x640 for the others
/// (`CAMERA_SIZE`).
const OWN_SIZE: usize = 4;
const SENT_SIZE: usize = 8;
/// Pictures per second.
const RATE: u32 = 15;

/// The camera is on until this is dropped.
struct Camera {
    video: Option<Video>,
    events: Sender<Event>,
}

pub fn camera(
    events: Sender<Event>,
    mut send: Box<dyn FnMut(Picture) + Send>,
) -> Result<Box<dyn calls::Camera>, String> {
    let screen = events.clone();
    let preview = Preview {
        size: OWN_SIZE,
        position: OWN,
        spot: false,
        show: Box::new(move |picture| {
            let _ = screen.send(Event::Preview(Some(picture)));
        }),
    };
    let encoding = Encoding {
        size: SENT_SIZE,
        bits_per_second: MOST_BITS,
        send: Box::new(move |packet: Packet| {
            #[cfg(feature = "remote")]
            if !crate::remote::calls::may_send() {
                return;
            }
            send(Picture {
                data: packet.data,
                time: Duration::from_micros(packet.captured as u64),
            });
        }),
    };
    #[cfg(feature = "remote")]
    crate::remote::calls::camera_starts();
    let video = Video::start(Some(preview), Some(encoding), RATE, None);
    let camera = Camera {
        video: Some(video.map_err(|e| e.to_string())?),
        events,
    };
    // An error here switches the camera off again.
    #[cfg(feature = "remote")]
    if let Some(video) = &camera.video {
        crate::remote::calls::camera_started(video).map_err(|e| e.to_string())?;
    }
    info!("camera: on for a call");
    Ok(Box::new(camera))
}

impl calls::Camera for Camera {
    fn set_bitrate(&self, bits_per_second: u32) {
        if let Some(video) = &self.video {
            video.control.set_bitrate(bits_per_second);
        }
    }

    fn set_rate(&self, pictures: u32) {
        if let Some(video) = &self.video {
            video.control.set_rate(pictures);
        }
    }

    fn request_key_frame(&self) {
        if let Some(video) = &self.video {
            video.control.request_key_frame();
        }
    }
}

/// Per cent of the core that decodes and draws. Below that it has time left, and pictures
/// were left out because the network brought several at once.
const BUSY: i64 = 92;

/// Gaps in the sound since the last time, and whether more than one picture in ten of
/// somebody else was left out for lack of time.
pub fn late() -> Late {
    static GAPS: AtomicU32 = AtomicU32::new(0);
    let (out, missed) = audio::gaps();
    let gaps = out.wrapping_add(missed);
    let gaps = gaps.wrapping_sub(GAPS.swap(gaps, Ordering::Relaxed));
    let left_out = player::LEFT_OUT.swap(0, Ordering::Relaxed);
    let shown = player::SHOWN.swap(0, Ordering::Relaxed);
    let busy = busy();
    if gaps > 0 || left_out > 0 {
        info!(
            "video: {shown} pictures for the screen, {left_out} left out, {gaps} gaps in the sound, core 0 at {busy} %"
        );
    }
    Late {
        gaps,
        pictures: busy >= BUSY && left_out * 9 > shown,
    }
}

/// Per cent of core 0 since the last call.
fn busy() -> i64 {
    static LAST: Mutex<(i64, u32)> = Mutex::new((0, 0));
    let now = unsafe { (esp_timer_get_time(), ulTaskGetIdleRunTimeCounterForCore(0)) };
    let last = core::mem::replace(&mut *LAST.lock().unwrap(), now);
    let idle = i64::from(now.1.wrapping_sub(last.1));
    100 - idle * 100 / (now.0 - last.0).max(1)
}

impl Drop for Camera {
    fn drop(&mut self) {
        // Waits for its task, so that no picture comes after the last event.
        self.video = None;
        let _ = self.events.send(Event::Preview(None));
        info!("camera: off");
    }
}

struct Other {
    player: Option<Player>,
    events: Sender<Event>,
}

pub fn player(
    events: Sender<Event>,
    want_key_frame: Box<dyn FnMut() + Send>,
) -> Option<Box<dyn calls::Player>> {
    let screen = events.clone();
    let output = Output {
        area: OTHER,
        show: Box::new(move |picture| {
            let _ = screen.send(Event::Shared(Some(picture)));
        }),
        want_key_frame,
    };
    match Player::start(Core::Core0, output) {
        Ok(player) => Some(Box::new(Other {
            player: Some(player),
            events,
        })),
        Err(e) => {
            error!("no task for the video: {e}");
            None
        }
    }
}

impl calls::Player for Other {
    fn push(&mut self, data: Vec<u8>, gap: bool) {
        if let Some(player) = &mut self.player {
            player.push(data, gap);
        }
    }
}

impl Drop for Other {
    fn drop(&mut self) {
        if let Some(player) = self.player.take() {
            info!("video: {}", player.take_stats());
        }
        let _ = self.events.send(Event::Shared(None));
    }
}
