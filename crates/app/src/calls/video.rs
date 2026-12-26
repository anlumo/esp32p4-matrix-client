//! The videos of a call. A task of their own has the camera, so that it goes off at once
//! when the call is over, whatever the network does at that moment.

use p4m_core::channel::Sender;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use log::{info, warn};
use p4m_client::room::Room;
use p4m_livekit::crypt::Codec;
use p4m_livekit::session::{Event, Kind as Media, Session, Track};
use p4m_rtc::member::Member;

use super::pace::{Late, Pace};
use super::stage::Stage;
use super::view::Shown;
use super::{Active, Calls, seen};

/// Width and height of our video, upright.
pub const CAMERA_SIZE: (u32, u32) = (352, 640);
/// Bits per second. More does not look better with this encoder.
pub const MOST_BITS: u32 = 600_000;
/// Below that there is nothing left to recognise.
const LEAST_BITS: u32 = 100_000;
/// For our sound, with all that is added on the way.
const SOUND_BITS: u32 = 60_000;
/// Pictures that may wait for the encryption. When there are more, it cannot keep up.
const WAITING: u32 = 3;
/// So many of ours may be left out for that in 3 s without a consequence.
const MAY_SKIP: u32 = 3;
/// Who speaks is looked at so often.
const LOOK: Duration = Duration::from_millis(500);

/// A picture of our camera as H.264.
pub struct Picture {
    pub data: Vec<u8>,
    /// When it was taken, counted from any point. It has to be the same one when the
    /// camera starts again, or the others drop the pictures as too old.
    pub time: Duration,
}

/// The camera is on for as long as this exists. The host shows our own picture.
pub trait Camera: Send {
    fn set_bitrate(&self, bits_per_second: u32);
    /// Pictures per second. It begins with 15.
    fn set_rate(&self, pictures: u32);
    fn request_key_frame(&self);
}

/// Shows the video of one of the others for as long as this exists.
pub trait Player: Send {
    /// The next frame. Must not wait. `gap`: something is missing before it.
    fn push(&mut self, data: Vec<u8>, gap: bool);
}

/// What the session and the task share.
pub(super) struct Videos {
    stage: Mutex<Stage>,
    camera: Mutex<Option<Box<dyn Camera>>>,
    /// With the track that it shows.
    player: Mutex<Option<(String, Box<dyn Player>)>>,
    /// The screen shows the chats at the moment.
    hidden: AtomicBool,
    bits: AtomicU32,
    /// Pictures of ours that were left out because the encryption is too slow.
    skipped: AtomicU32,
    /// Dropped when the camera is off for good.
    running: Mutex<Option<Sender<()>>>,
}

impl Videos {
    pub fn new(running: Sender<()>) -> Self {
        Self {
            stage: Default::default(),
            camera: Default::default(),
            player: Default::default(),
            hidden: Default::default(),
            bits: Default::default(),
            skipped: Default::default(),
            running: Mutex::new(Some(running)),
        }
    }

    pub fn running(&self) -> Option<Sender<()>> {
        self.running.lock().unwrap().take()
    }

    /// Before a new connection, where everybody comes anew.
    pub fn prepare(&self, session: &mut Session) {
        self.stage.lock().unwrap().clear();
        if let Some((id, _)) = &*self.player.lock().unwrap() {
            session.watch(id, true);
        }
    }

    /// What the session says about videos. Runs in its task.
    pub fn hear(&self, event: Event, plays: impl Fn(Codec) -> bool) {
        let now = Instant::now();
        match event {
            Event::Frame(frame) => {
                if let Some((id, player)) = &mut *self.player.lock().unwrap()
                    && *id == frame.id
                {
                    player.push(frame.data, frame.gap);
                }
            }
            Event::Track(Track { screen: true, .. }) => {}
            Event::Track(track) => {
                let camera = track.kind == Media::Video;
                let on = camera && !track.muted && track.codec.is_none_or(plays);
                let mut stage = self.stage.lock().unwrap();
                stage.track(&track.identity, &track.id, camera, on, now);
            }
            Event::Gone { id } => self.stage.lock().unwrap().gone(&id),
            Event::Speaks { identity, on } => {
                log::debug!("call: {identity} speaks: {on}");
                self.stage.lock().unwrap().speaks(&identity, on, now);
            }
            Event::KeyFrameWanted => {
                if let Some(camera) = &*self.camera.lock().unwrap() {
                    camera.request_key_frame();
                }
            }
            Event::Bandwidth(all) => self.set_bandwidth(all),
            _ => {}
        }
    }

    fn set_bandwidth(&self, all: u32) {
        // Some of it is for the packets around the video.
        let bits = (all.saturating_sub(SOUND_BITS) / 10 * 9).clamp(LEAST_BITS, MOST_BITS);
        let before = self.bits.load(Ordering::Relaxed);
        if bits.abs_diff(before) > before / 20 {
            info!("call: {} kbit/s for our video", bits / 1000);
            self.bits.store(bits, Ordering::Relaxed);
            if let Some(camera) = &*self.camera.lock().unwrap() {
                camera.set_bitrate(bits);
            }
        }
    }

    pub fn hide(&self, hidden: bool) {
        self.hidden.store(hidden, Ordering::Relaxed);
    }
}

impl Active {
    fn with_session(&self, task: impl FnOnce(&mut Session, Instant) + Send + 'static) {
        if let Some(call) = &*self.media.lock().unwrap() {
            call.with(task);
        }
    }

    fn switch_camera(self: &Arc<Self>, calls: &Calls, on: bool) {
        // Out of the lock before the camera is switched off, which takes a moment.
        let camera = self.videos.camera.lock().unwrap().take();
        drop(camera);
        if on {
            match calls.host.camera(self.sender()) {
                Ok(camera) => {
                    let bits = self.videos.bits.load(Ordering::Relaxed);
                    if bits != 0 {
                        camera.set_bitrate(bits);
                    }
                    *self.videos.camera.lock().unwrap() = Some(camera);
                }
                Err(e) => {
                    warn!("no camera: {e}");
                    self.progress().camera_failed();
                    // The connection may have told the others already.
                    return self.with_session(|session, _| show_camera(session, false));
                }
            }
        }
        self.with_session(move |session, _| show_camera(session, on));
    }

    /// What came too late since the last time.
    fn late(&self, calls: &Calls) -> Late {
        let skipped = self.videos.skipped.swap(0, Ordering::Relaxed) > MAY_SKIP;
        let late = calls.host.late();
        Late {
            pictures: late.pictures || skipped,
            ..late
        }
    }

    /// What the camera does with its pictures.
    fn sender(self: &Arc<Self>) -> Box<dyn FnMut(Picture) + Send> {
        let (to, waiting) = (self.clone(), Arc::new(AtomicU32::new(0)));
        Box::new(move |picture| {
            if to.is_over() {
                return;
            }
            if waiting.load(Ordering::Relaxed) >= WAITING {
                to.videos.skipped.fetch_add(1, Ordering::Relaxed);
                return to.with_session(|session, _| session.skip_picture());
            }
            let place = Place::take(&waiting);
            to.with_session(move |session, now| {
                drop(place);
                session.send_picture(&picture.data, picture.time, now);
            });
        })
    }

    /// Show this track instead of the one before.
    fn play(self: &Arc<Self>, calls: &Calls, next: Option<String>) {
        let mut player = self.videos.player.lock().unwrap();
        let before = player.as_ref().map(|(id, _)| id.clone());
        if before == next {
            return;
        }
        let old = player.take();
        drop(player);
        // Waits for the decoder, and the session must not wait with it.
        drop(old);
        if let Some(id) = before {
            self.with_session(move |session, _| session.watch(&id, false));
        }
        let Some(id) = next else { return };
        info!("call: the video {id} is on the screen");
        let (to, track) = (self.clone(), id.clone());
        let want = move || {
            let track = track.clone();
            to.with_session(move |session, _| session.want_key_frame(&track));
        };
        if let Some(new) = calls.host.player(Box::new(want)) {
            *self.videos.player.lock().unwrap() = Some((id.clone(), new));
            self.with_session(move |session, _| session.watch(&id, true));
        }
    }
}

/// Of a picture that waits for the session. Without a connection nobody ever takes the
/// picture, and its place has to become free then too: with all of them taken, nothing of
/// our video was sent until the end of the call.
struct Place(Arc<AtomicU32>);

impl Place {
    fn take(waiting: &Arc<AtomicU32>) -> Self {
        waiting.fetch_add(1, Ordering::Relaxed);
        Self(waiting.clone())
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Tell the others whether there is something to see.
pub(super) fn show_camera(session: &mut Session, on: bool) {
    if on {
        session.publish(Media::Video, CAMERA_SIZE);
    }
    session.mute(Media::Video, !on);
}

impl Calls {
    /// The task with the camera, and which decides whom to show.
    pub(super) fn show_videos(self: &Arc<Self>, active: &Arc<Active>) {
        let running = active.videos.running();
        let (mut last, mut camera) = (0, false);
        let mut pace = Pace::new(Instant::now());
        let mut known: Option<(String, String)> = None;
        while !active.is_over() {
            let wanted = active.progress().camera_may_be_on();
            if camera != wanted {
                active.switch_camera(self, wanted);
                // It is no longer wanted if it does not work.
                camera = wanted && active.progress().camera_may_be_on();
                // What happened before does not count, nor does the start.
                active.late(self);
                pace = Pace::new(Instant::now());
                continue;
            }
            if camera && pace.step(Instant::now(), || active.late(self)) {
                info!("call: {} pictures of ours per second", pace.rate());
                if let Some(camera) = &*active.videos.camera.lock().unwrap() {
                    camera.set_rate(pace.rate());
                }
            }
            let (chosen, videos) = {
                let mut stage = active.videos.stage.lock().unwrap();
                (stage.choose(Instant::now()), stage.has_videos())
            };
            let video = chosen.as_ref().and_then(|(_, video)| video.clone());
            let hidden = active.videos.hidden.load(Ordering::Relaxed);
            active.play(self, video.clone().filter(|_| !hidden));
            let who = chosen.map(|(identity, _)| identity);
            if known.as_ref().map(|(identity, _)| identity) != who.as_ref() {
                known = who.and_then(|who| Some((who.clone(), active.name_of(&who)?)));
            }
            let name = known.as_ref().map(|(_, name)| name.clone());
            let name = name.filter(|_| camera || videos);
            active.progress().shown = name.map(|name| Shown {
                name,
                picture: video.is_some(),
            });
            self.refresh(active);
            active.wake.wait(&mut last, LOOK);
        }
        // Not in one line, or the lock is held until the camera is off.
        let camera = active.videos.camera.lock().unwrap().take();
        drop(camera);
        let player = active.videos.player.lock().unwrap().take();
        drop(player);
        drop(running);
    }
}

impl Active {
    /// `None` as long as we do not know who it is.
    fn name_of(&self, identity: &str) -> Option<String> {
        let members = seen(&self.client, &self.room);
        let is_it = |m: &&Member| m.identities().iter().any(|i| i == identity);
        let user = &members.iter().find(is_it)?.user;
        let name = |room: &Room| room.member_name(user).to_string();
        self.client.with_room(&self.room, name)
    }
}
