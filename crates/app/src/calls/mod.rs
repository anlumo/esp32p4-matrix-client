//! Calls. Each has tasks of its own: one stays in the call and decides when it is over,
//! one exchanges the keys, one keeps the connection to LiveKit, one has the camera and
//! chooses whom to show, and the host has the sound. The screens get a [`View`] whenever
//! something about it is different.

mod pace;
mod sound;
mod stage;
mod video;
mod view;

use p4m_core::channel::{Receiver, RecvTimeoutError, channel};
use p4m_core::lock::LongLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use log::{info, warn};
use p4m_client::api::Error;
use p4m_client::client::Client;
use p4m_client::signal::Signal;
use p4m_livekit::crypt::Codec;
use p4m_livekit::run;
use p4m_livekit::session::{Event, Kind as Media, Session};
use p4m_livekit::signal::End;
use p4m_rtc::keys::{MediaKeys, News};
use p4m_rtc::member::{Intent, Member, Own, members};
use p4m_rtc::presence::Presence;
use p4m_rtc::ring::{self, Kind};
use p4m_rtc::{now, transport};
use p4m_sound::tones::Tone;
use ruma::{OwnedRoomId, RoomId};

use crate::matrix::{Host, Update, error_text};
pub use pace::Late;
pub use sound::{Hearing, Speaking};
use sound::{Input, Pipe};
use video::Videos;
pub use video::{CAMERA_SIZE, Camera, MOST_BITS, Picture, Player};
use view::Progress;
pub use view::{CameraState, Ending, Phase, Shown, View};

/// Nobody has answered. The others stop ringing after 90 s too.
const RINGS: Duration = Duration::from_secs(90);
/// Without sound for this long, the call is over.
const NO_MEDIA: Duration = Duration::from_secs(60);
/// The tone after the others are gone.
const BUSY: Duration = Duration::from_millis(1900);
/// So often LiveKit may refuse us in a row.
const REFUSALS: u32 = 3;
const RETRY: Duration = Duration::from_secs(2);
/// The camera needs less than a second to go off.
const CAMERA_OFF: Duration = Duration::from_secs(10);

/// Wakes the tasks of a call. Each remembers what it has seen.
#[derive(Default)]
struct Wake(Mutex<u32>, Condvar);

impl Wake {
    fn wake(&self) {
        *self.0.lock().unwrap() += 1;
        self.1.notify_all();
    }

    /// Wait for something new since `seen`, but not longer than this.
    fn wait(&self, seen: &mut u32, time: Duration) {
        let count = self.0.lock().unwrap();
        // The condition variable of ESP-IDF cannot wait forever.
        let time = time.min(Duration::from_secs(60));
        let (count, _) = self
            .1
            .wait_timeout_while(count, time, |count| count == seen)
            .unwrap();
        *seen = *count;
    }
}

/// The call we are in.
struct Active {
    client: Arc<Client>,
    room: OwnedRoomId,
    /// The call that rang here and that the user has accepted.
    accepted: Option<ring::Call>,
    progress: Mutex<Progress>,
    over: AtomicBool,
    wake: Wake,
    /// For the task with the keys.
    signals: Mutex<Vec<Signal>>,
    /// All keys so far, for a new connection. Locked after `media`.
    keys: Mutex<Vec<News>>,
    media: Mutex<Option<run::Call>>,
    pipe: Arc<Pipe>,
    videos: Videos,
    start: Instant,
}

#[derive(Default)]
struct State {
    active: Option<Arc<Active>>,
    ringing: Option<ring::Call>,
    /// What the screens know.
    shown: Option<View>,
}

pub struct Calls {
    host: Arc<dyn Host>,
    state: Mutex<State>,
    /// Held by a call until it has left: the next one uses the same state event and the
    /// same loudspeaker.
    turn: LongLock<()>,
}

fn seen(client: &Client, room: &RoomId) -> Vec<Member> {
    client
        .with_room(room, |room| members(room, now()))
        .unwrap_or_default()
}

fn set_key(session: &mut Session, news: &(bool, u8, p4m_rtc::keys::Key, Vec<String>)) {
    let (own, index, key, identities) = news;
    if *own {
        session.set_own_key(*index, key.as_bytes());
        return;
    }
    for identity in identities {
        session.set_key(identity, *index, key.as_bytes());
    }
}

impl Active {
    fn is_over(&self) -> bool {
        self.over.load(Ordering::Relaxed)
    }

    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap()
    }

    fn send_key(call: &run::Call, news: &News) {
        let news = (
            news.own,
            news.index,
            news.key.clone(),
            news.identities.clone(),
        );
        call.with(move |session, _| set_key(session, &news));
    }

    /// Those in the call without this device.
    fn others(&self) -> Vec<Member> {
        let (user, device) = (self.client.user().as_str(), self.client.device());
        let mut members = seen(&self.client, &self.room);
        members.retain(|m| !m.is(user, device));
        members
    }
}

impl Calls {
    pub(crate) fn new(host: Arc<dyn Host>) -> Arc<Self> {
        Arc::new(Self {
            host,
            state: Default::default(),
            turn: Default::default(),
        })
    }

    /// Tell the screens, if this is something new.
    fn show(&self, state: &mut State, view: Option<View>) {
        if state.shown != view {
            if let Some(view) = &view {
                let count = view.others.len();
                info!(
                    "call: {:?}, {count} others, camera {:?}",
                    view.phase, view.camera
                );
            }
            state.shown = view.clone();
            self.host.report(Update::Call(view));
        }
    }

    /// Bring the screens up to date with this call, if it is still the one.
    fn refresh(&self, active: &Arc<Active>) {
        let mut state = self.state.lock().unwrap();
        if state.is(active) {
            let view = active.progress().view(&active.room);
            active.pipe.set_tone(match view.phase {
                Phase::Calling => Tone::Dial,
                _ => Tone::None,
            });
            self.show(&mut state, Some(view));
        }
    }

    /// The call is over: for a reason, or because the user wants it.
    fn end(&self, active: &Arc<Active>, ending: Option<Ending>) {
        let mut state = self.state.lock().unwrap();
        if active.over.swap(true, Ordering::Relaxed) {
            return;
        }
        info!("the call is over: {ending:?}");
        if state.is(active) {
            state.active = None;
            let view = active.progress().view(&active.room);
            let view = ending.clone().map(|ending| View {
                phase: Phase::Over(ending),
                camera: CameraState::Off,
                shown: None,
                ..view
            });
            self.show(&mut state, view);
        }
        drop(state);
        match ending {
            None => active.pipe.close(Duration::ZERO),
            Some(_) => {
                active.pipe.set_tone(Tone::Busy);
                active.pipe.close(BUSY);
            }
        }
        active.wake.wake();
    }

    /// Call the others in a room, or join the call that is there. `camera`: the user wants
    /// to be seen.
    pub(crate) fn start(self: &Arc<Self>, client: Arc<Client>, room: &RoomId, camera: bool) {
        let own = client.user().as_str();
        let look = |room: &p4m_client::room::Room| {
            let name = room.display_name(own).unwrap_or_default();
            (name, room.recipients().count() <= 2)
        };
        let Some((name, direct)) = client.with_room(room, look) else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        if state.active.is_some() {
            return;
        }
        let start = Instant::now();
        let (pipe, sounds, played) = Pipe::new(start);
        let (running, camera_off) = channel();
        let mut progress = Progress::new(name, direct);
        progress.want_camera(camera);
        let active = Arc::new(Active {
            client,
            room: room.to_owned(),
            accepted: state.ringing.take().filter(|call| call.room == room),
            progress: Mutex::new(progress),
            over: AtomicBool::new(false),
            wake: Default::default(),
            signals: Default::default(),
            keys: Default::default(),
            media: Default::default(),
            pipe,
            videos: Videos::new(running),
            start,
        });
        // Who is there now can be gone before the first look.
        let others = names(&active, &active.others());
        active.progress().look(others, start);
        state.active = Some(active.clone());
        drop(state);
        self.refresh(&active);
        let calls = self.clone();
        let work = move || calls.stay(&active, sounds, &played, &camera_off);
        self.host.spawn("call", Box::new(work));
    }

    /// From joining to leaving.
    fn stay(
        self: &Arc<Self>,
        active: &Arc<Active>,
        sounds: Receiver<Input>,
        played: &Receiver<()>,
        camera_off: &Receiver<()>,
    ) {
        let _turn = self.turn.lock();
        if active.is_over() {
            return active.turn_down();
        }
        let hearing = Hearing::new(active.pipe.clone(), sounds);
        let to = active.clone();
        let send = move |packet: Vec<u8>, time, level| {
            if let Some(call) = &*to.media.lock().unwrap() {
                call.with(move |session, now| session.send_sound(&packet, time, level, now));
            }
        };
        self.host.converse(hearing, Speaking::new(Box::new(send)));
        if let Err(e) = self.take_part(active) {
            warn!("call: {e}");
            self.end(active, Some(Ending::Failed(error_text(&e))));
        }
        active.turn_down();
        // An error is returned when the sound is over.
        if played.recv_timeout(BUSY + RETRY) == Err(RecvTimeoutError::Timeout) {
            warn!("the sound of the call does not end");
        }
        // There is only one camera for the next call. If the task has not started yet, it
        // will not switch it on any more.
        drop(active.videos.running());
        if camera_off.recv_timeout(CAMERA_OFF) == Err(RecvTimeoutError::Timeout) {
            warn!("the camera does not go off");
        }
    }

    fn take_part(self: &Arc<Self>, active: &Arc<Active>) -> Result<(), Error> {
        let (client, room) = (&active.client, &active.room);
        let Some(transport) = transport::discover(client)? else {
            let reason = "Dein Server kann keine Anrufe";
            self.end(active, Some(Ending::Failed(reason.into())));
            return Ok(());
        };
        let intent = match active.progress().view(room).camera {
            CameraState::Off => Intent::Audio,
            _ => Intent::Video,
        };
        let own = Own {
            user: client.user().to_string(),
            device: client.device().into(),
            intent,
            transport,
        };
        // Only who is in this list may have a key.
        client.load_members(room)?;
        let people = client.with_room(room, |r| r.recipients().count());
        active.progress().direct = people.unwrap_or(0) <= 2;
        let mut presence = Presence::new(client.clone(), room.clone(), own.clone());
        if active.is_over() {
            return Ok(());
        }
        // The others are told only by the first.
        let mut first = active.others().is_empty();
        for (name, work) in [
            ("keys", Self::exchange_keys as fn(&Self, &Arc<Active>, Own)),
            ("media", Self::connect),
        ] {
            let (calls, active, own) = (self.clone(), active.clone(), own.clone());
            let work = move || work(&calls, &active, own);
            self.host.spawn(name, Box::new(work));
        }
        let (calls, to) = (self.clone(), active.clone());
        self.host
            .spawn("videos", Box::new(move || calls.show_videos(&to)));
        let (mut last, mut result) = (0, Ok(()));
        while !active.is_over() {
            // This must not be late, so other tasks do what can take long.
            let wait = match presence.step(active.start.elapsed(), &seen(client, room)) {
                Ok(wait) => wait,
                Err(e) => {
                    result = Err(e);
                    break;
                }
            };
            if let Some(membership) = presence.event_id()
                && std::mem::take(&mut first)
                && !active.is_over()
            {
                let kind = match active.progress().direct {
                    true => Kind::Ring,
                    false => Kind::Message,
                };
                match ring::call(client, room, membership, kind, intent) {
                    Ok(id) => {
                        let mut progress = active.progress();
                        progress.notification = Some(id);
                        progress.rang = Some(Instant::now());
                    }
                    Err(e) if e.is_temporary() => {
                        warn!("the others do not know of the call yet: {e}");
                        first = true;
                    }
                    Err(e) => {
                        result = Err(e);
                        break;
                    }
                }
            }
            let wait = wait.min(self.look_around(active));
            active.wake.wait(&mut last, wait);
        }
        if let Err(e) = &result {
            // Before leaving, which can take a while.
            self.end(active, Some(Ending::Failed(error_text(e))));
        }
        if let Some(call) = active.media.lock().unwrap().take() {
            call.with(|session, _| session.leave());
        }
        if let Err(e) = presence.leave() {
            warn!("leaving the call: {e}");
        }
        result
    }

    /// See who is there and whether the call goes on. Returns when to look again.
    fn look_around(self: &Arc<Self>, active: &Arc<Active>) -> Duration {
        let others = names(active, &active.others());
        let (ending, wait) = active.progress().look(others, Instant::now());
        match ending {
            Some(ending) => self.end(active, Some(ending)),
            None => self.refresh(active),
        }
        wait
    }

    /// The task with the keys.
    fn exchange_keys(&self, active: &Arc<Active>, own: Own) {
        let (client, room) = (active.client.clone(), active.room.clone());
        let mut last = 0;
        let mut keys = match MediaKeys::new(client, room, own, active.start.elapsed()) {
            Ok(keys) => keys,
            Err(e) => {
                warn!("keys for the call: {e}");
                return self.end(active, Some(Ending::Failed(error_text(&e))));
            }
        };
        while !active.is_over() {
            let signals = std::mem::take(&mut *active.signals.lock().unwrap());
            let members = seen(&active.client, &active.room);
            let (news, wait) = keys.step(&signals, &members, active.start.elapsed());
            for key in news {
                let media = active.media.lock().unwrap();
                if let Some(call) = &*media {
                    Active::send_key(call, &key);
                }
                active.keys.lock().unwrap().push(key);
            }
            active.wake.wait(&mut last, wait);
        }
    }

    /// The task with the connection to LiveKit.
    fn connect(&self, active: &Arc<Active>, own: Own) {
        let (client, mut last, mut refusals) = (&active.client, 0, 0);
        let encrypted = client.is_encrypted(&active.room).unwrap_or(true);
        while !active.is_over() {
            let (user, role) = (client.user(), transport::Role::Send);
            let access = transport::access(client, &active.room, &own, &own.transport, user, role);
            let access = match access {
                Ok(access) => access,
                Err(e) if e.is_temporary() => {
                    warn!("no token for LiveKit yet: {e}");
                    active.pause(&mut last, RETRY);
                    continue;
                }
                Err(e) => {
                    warn!("no token for LiveKit: {e}");
                    return self.end(active, Some(Ending::Failed(error_text(&e))));
                }
            };
            let end = self.hold(active, &access, encrypted);
            match end {
                None | Some(End::Left) => return,
                Some(End::Refused | End::Dismissed(_)) if refusals < REFUSALS => refusals += 1,
                Some(end) => {
                    warn!("LiveKit: {end:?}");
                    return self.end(active, Some(Ending::Lost));
                }
            }
            active.pause(&mut last, RETRY);
        }
    }

    /// One stay at LiveKit, until it ends. `None` if the call is over.
    fn hold(
        &self,
        active: &Arc<Active>,
        access: &transport::Access,
        encrypted: bool,
    ) -> Option<End> {
        let mut session = Session::new(&access.url, &access.token, encrypted, Instant::now());
        session.publish(Media::Audio, (0, 0));
        session.mute(Media::Audio, active.progress().muted);
        let (sender, ended) = channel();
        let (to, host) = (active.clone(), self.host.clone());
        let on_event = move |_: &mut Session, event: Event| match event {
            Event::Frame(frame) if frame.codec == Codec::Opus => {
                to.pipe.push(Input::Frame(frame, to.pipe.now()));
            }
            Event::Media(up) => {
                info!("call: the media gets through: {up}");
                to.progress().media = up;
                to.wake.wake();
            }
            Event::Ended(end) => {
                to.progress().media = false;
                let _ = sender.send(end);
                to.wake.wake();
            }
            Event::Connected | Event::Interrupted => info!("call: {event:?}"),
            event => {
                match &event {
                    Event::Gone { id } => to.pipe.push(Input::Gone(id.clone())),
                    Event::Track(track) => {
                        let on = if track.muted { "off" } else { "on" };
                        info!("call: {:?} of {} is {on}", track.kind, track.identity);
                    }
                    _ => {}
                }
                let people = !matches!(event, Event::Frame(_) | Event::Bandwidth(_));
                to.videos.hear(event, |codec| host.plays(codec));
                if people {
                    to.wake.wake();
                }
            }
        };
        {
            // Locked, so that no key comes in between.
            let mut media = active.media.lock().unwrap();
            if active.is_over() {
                return None;
            }
            active.videos.prepare(&mut session);
            if active.progress().camera_may_be_on() {
                video::show_camera(&mut session, true);
            }
            let call = run::Call::start(self.host.net(), session, on_event);
            for key in &*active.keys.lock().unwrap() {
                Active::send_key(&call, key);
            }
            *media = Some(call);
        }
        ended.recv().ok()
    }

    /// Called after every sync.
    pub(crate) fn synced(&self, client: &Arc<Client>) {
        let active = self.state.lock().unwrap().active.clone();
        for signal in client.take_signals() {
            match ring::hear(client, &signal) {
                Ok(Some(call)) => self.called(client, call),
                Ok(None) => {}
                Err(e) => warn!("somebody calls: {e}"),
            }
            let declined_here = {
                let state = self.state.lock().unwrap();
                let ringing = state.ringing.as_ref();
                ringing.is_some_and(|call| {
                    ring::declined(&signal, &call.id) == Some(client.user().as_str())
                })
            };
            if declined_here {
                self.stop_ringing(None);
            }
            let Some(active) = &active else { continue };
            let declined = {
                let progress = active.progress();
                let id = progress.notification.as_deref();
                id.is_some_and(|id| ring::declined(&signal, id).is_some()) && progress.direct
            };
            if declined && active.others().is_empty() {
                self.end(active, Some(Ending::Declined));
            }
            active.signals.lock().unwrap().push(signal);
        }
        if let Some(active) = &active {
            active.wake.wake();
        }

        let ringing = self.state.lock().unwrap().ringing.clone();
        if let Some(call) = ringing {
            let own = client.user().as_str();
            let over = |room: &_| {
                let elsewhere = members(room, now()).iter().any(|m| m.user == own);
                (call.is_over(room, own, now()), elsewhere)
            };
            match client.with_room(&call.room, over) {
                Some((false, _)) => {}
                Some((true, false)) => self.stop_ringing(Some(Ending::Missed)),
                // Another device of the user has taken the call.
                _ => self.stop_ringing(None),
            }
        }
    }

    fn called(&self, client: &Client, call: ring::Call) {
        if call.kind != Kind::Ring {
            // The room shows that there is a call.
            return;
        }
        let own = client.user().as_str();
        let look = |room: &p4m_client::room::Room| {
            let name = room.display_name(own).unwrap_or_default();
            (name, room.member_name(&call.caller).to_string())
        };
        let Some((name, caller)) = client.with_room(&call.room, look) else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        // When both call at once, both are in the call already.
        if state.active.is_some() || state.ringing.is_some() {
            info!("another call, but there is one already");
            return;
        }
        let view = View {
            room: call.room.clone(),
            name,
            phase: Phase::Incoming,
            others: vec![caller],
            since: None,
            muted: false,
            with_video: call.intent == Intent::Video,
            camera: CameraState::Off,
            shown: None,
        };
        state.ringing = Some(call);
        self.show(&mut state, Some(view));
    }

    fn stop_ringing(&self, ending: Option<Ending>) {
        let mut state = self.state.lock().unwrap();
        if state.ringing.take().is_some() {
            let view = state.shown.clone().zip(ending).map(|(view, ending)| View {
                phase: Phase::Over(ending),
                ..view
            });
            self.show(&mut state, view);
        }
    }

    /// The room of the call that rings.
    pub(crate) fn ringing(&self) -> Option<OwnedRoomId> {
        let state = self.state.lock().unwrap();
        state.ringing.as_ref().map(|call| call.room.clone())
    }

    /// Stop ringing here. The call still has to be declined at the server.
    pub(crate) fn decline(&self) -> Option<ring::Call> {
        let call = self.state.lock().unwrap().ringing.clone();
        self.stop_ringing(None);
        call
    }

    pub(crate) fn hang_up(&self) {
        let active = self.state.lock().unwrap().active.clone();
        if let Some(active) = active {
            self.end(&active, None);
        }
    }

    /// Hang up and wait until we have left, because the login ends.
    pub(crate) fn close(&self) {
        self.stop_ringing(None);
        self.hang_up();
        for _ in 0..50 {
            if self.turn.is_free() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub(crate) fn mute(&self, muted: bool) {
        let active = self.state.lock().unwrap().active.clone();
        let Some(active) = active else { return };
        active.progress().muted = muted;
        if let Some(call) = &*active.media.lock().unwrap() {
            call.with(move |session, _| session.mute(Media::Audio, muted));
        }
        self.refresh(&active);
    }

    /// The user switches the camera on or off.
    pub(crate) fn camera(&self, on: bool) {
        let active = self.state.lock().unwrap().active.clone();
        let Some(active) = active else { return };
        active.progress().want_camera(on);
        self.refresh(&active);
        active.wake.wake();
    }

    /// Whether the call covers the screen. If not, nobody can see the videos.
    pub(crate) fn cover_screen(&self, covers: bool) {
        let active = self.state.lock().unwrap().active.clone();
        let Some(active) = active else { return };
        active.videos.hide(!covers);
        active.wake.wake();
    }

    /// Do not wait until the connection notices that it is of no use any more.
    pub(crate) fn network_is_up(&self) {
        let active = self.state.lock().unwrap().active.clone();
        if let Some(active) = active
            && let Some(call) = &*active.media.lock().unwrap()
        {
            call.with(|session, now| session.reconnect(true, now));
        }
    }

    /// What the screens show.
    pub fn view(&self) -> Option<View> {
        self.state.lock().unwrap().shown.clone()
    }

    /// How the sound of the others arrives.
    pub fn sound(&self) -> Vec<p4m_sound::Stats> {
        let active = self.state.lock().unwrap().active.clone();
        active.map(|a| a.pipe.stats()).unwrap_or_default()
    }
}

impl State {
    fn is(&self, active: &Arc<Active>) -> bool {
        self.active.as_ref().is_some_and(|a| Arc::ptr_eq(a, active))
    }
}

impl Active {
    /// If we never got as far as talking, it may still ring at the caller.
    fn turn_down(&self) {
        let talked = self.progress().view(&self.room).since.is_some();
        if let Some(call) = self.accepted.as_ref().filter(|_| !talked)
            && let Err(e) = call.decline(&self.client)
        {
            warn!("the caller does not know that we are gone: {e}");
        }
    }

    /// Wait this long, but not after the end.
    fn pause(&self, last: &mut u32, time: Duration) {
        let end = Instant::now() + time;
        while !self.is_over() && Instant::now() < end {
            self.wake.wait(last, end - Instant::now());
        }
    }
}

/// Everybody once, even with two devices.
fn names(active: &Active, members: &[Member]) -> Vec<String> {
    let mut users: Vec<&str> = members.iter().map(|m| &*m.user).collect();
    users.sort_unstable();
    users.dedup();
    let names = active.client.with_room(&active.room, |room| {
        let name = |user: &&str| room.member_name(user).to_string();
        users.iter().map(name).collect()
    });
    names.unwrap_or_default()
}
