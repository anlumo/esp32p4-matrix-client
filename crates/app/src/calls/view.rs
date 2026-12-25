//! What there is to say about a call, and when it is over. Without network and tasks.

use std::time::{Duration, Instant};

use ruma::{OwnedRoomId, RoomId};

use super::{NO_MEDIA, RINGS};

/// What the screens show of a call.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    pub room: OwnedRoomId,
    /// Of the room, which is that of the other one in a chat of two.
    pub name: String,
    pub phase: Phase,
    /// The names of the others in the call, or who is calling.
    pub others: Vec<String>,
    /// Since when we can talk.
    pub since: Option<Instant>,
    pub muted: bool,
    /// Of an incoming call: the caller wants to see us.
    pub with_video: bool,
    pub camera: CameraState,
    /// Who has the large picture, if there are videos in the call.
    pub shown: Option<Shown>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CameraState {
    #[default]
    Off,
    /// It goes on as soon as somebody else is in the call.
    Later,
    On,
    /// The user wanted it, but it does not work.
    Broken,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub name: String,
    /// Otherwise there is only the name to show.
    pub picture: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Somebody calls us.
    Incoming,
    /// It rings at the others.
    Calling,
    /// We are in the call and nobody else is.
    Waiting,
    Connecting,
    Talking,
    /// The connection is lost and tried again.
    Interrupted,
    Over(Ending),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    /// The other one has hung up or has disappeared.
    Left,
    Declined,
    NoAnswer,
    /// We did not answer.
    Missed,
    /// The connection did not come back.
    Lost,
    /// For the user to read.
    Failed(String),
}

/// How far the call is.
pub(super) struct Progress {
    name: String,
    /// A chat of two: when the other one leaves, the call is over.
    pub direct: bool,
    /// The event that made it ring at the others, and when.
    pub notification: Option<String>,
    pub rang: Option<Instant>,
    pub others: Vec<String>,
    /// Somebody was there.
    met: bool,
    /// Our sound gets through.
    pub media: bool,
    /// Since when it should, but does not.
    silent: Option<Instant>,
    since: Option<Instant>,
    pub muted: bool,
    /// The user has pressed something that says so.
    camera: bool,
    camera_broken: bool,
    pub shown: Option<Shown>,
}

impl Progress {
    pub fn new(name: String, direct: bool) -> Self {
        Self {
            name,
            direct,
            notification: None,
            rang: None,
            others: Vec::new(),
            met: false,
            media: false,
            silent: None,
            since: None,
            muted: false,
            camera: false,
            camera_broken: false,
            shown: None,
        }
    }

    pub fn want_camera(&mut self, on: bool) {
        (self.camera, self.camera_broken) = (on, false);
    }

    pub fn camera_failed(&mut self) {
        (self.camera, self.camera_broken) = (false, true);
    }

    /// The only answer to the question whether the camera may be on: the user wants it,
    /// and there is somebody to see it. It never is while a call only rings.
    pub fn camera_may_be_on(&self) -> bool {
        self.camera && !self.others.is_empty()
    }

    fn camera(&self) -> CameraState {
        match (self.camera, self.camera_broken) {
            _ if self.camera_may_be_on() => CameraState::On,
            (true, _) => CameraState::Later,
            (_, true) => CameraState::Broken,
            _ => CameraState::Off,
        }
    }

    /// Take in who is there. Returns whether the call is over, and when to look again.
    pub fn look(&mut self, others: Vec<String>, now: Instant) -> (Option<Ending>, Duration) {
        self.others = others;
        self.met |= !self.others.is_empty();
        if self.others.is_empty() {
            self.silent = None;
            if self.met {
                // Whoever comes next, maybe much later, must not see us by surprise.
                self.camera = false;
            }
            if !self.direct {
                return (None, Duration::MAX);
            }
            if self.met {
                return (Some(Ending::Left), Duration::MAX);
            }
            let Some(rang) = self.rang else {
                return (None, Duration::MAX);
            };
            return left(rang + RINGS, now, Ending::NoAnswer);
        }
        if self.media {
            self.silent = None;
            self.since.get_or_insert(now);
            return (None, Duration::MAX);
        }
        let silent = *self.silent.get_or_insert(now);
        left(silent + NO_MEDIA, now, Ending::Lost)
    }

    fn phase(&self) -> Phase {
        match (self.others.is_empty(), self.media, self.since) {
            // Only a chat of two rings.
            (true, ..) if self.direct && !self.met => Phase::Calling,
            (true, true, _) => Phase::Waiting,
            (_, true, Some(_)) => Phase::Talking,
            (_, false, Some(_)) => Phase::Interrupted,
            _ => Phase::Connecting,
        }
    }

    pub fn view(&self, room: &RoomId) -> View {
        View {
            room: room.to_owned(),
            name: self.name.clone(),
            phase: self.phase(),
            others: self.others.clone(),
            since: self.since,
            muted: self.muted,
            with_video: false,
            camera: self.camera(),
            shown: self.shown.clone(),
        }
    }
}

fn left(end: Instant, now: Instant, ending: Ending) -> (Option<Ending>, Duration) {
    match end.saturating_duration_since(now) {
        Duration::ZERO => (Some(ending), Duration::MAX),
        wait => (None, wait),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEVER: Duration = Duration::MAX;

    fn anna() -> Vec<String> {
        vec!["Anna".into()]
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn a_call_from_ringing_to_the_end() {
        let start = Instant::now();
        let mut p = Progress::new("Anna".into(), true);
        assert_eq!(p.look(vec![], start), (None, NEVER));
        assert_eq!(p.phase(), Phase::Calling);
        p.rang = Some(start);
        // Our own connection is there before anybody answers.
        p.media = true;
        assert_eq!(p.look(vec![], start + secs(30)), (None, secs(60)));
        assert_eq!((p.phase(), p.since), (Phase::Calling, None));
        assert_eq!(p.look(anna(), start + secs(40)), (None, NEVER));
        assert_eq!(p.phase(), Phase::Talking);
        assert_eq!(p.since, Some(start + secs(40)));
        assert_eq!(p.look(vec![], start + secs(99)).0, Some(Ending::Left));
    }

    #[test]
    fn nobody_answers() {
        let start = Instant::now();
        let mut p = Progress::new("Anna".into(), true);
        p.rang = Some(start);
        assert_eq!(p.look(vec![], start + secs(89)), (None, secs(1)));
        assert_eq!(p.look(vec![], start + RINGS).0, Some(Ending::NoAnswer));
    }

    #[test]
    fn a_connection_that_does_not_come_back_ends_the_call() {
        let start = Instant::now();
        let mut p = Progress::new("Anna".into(), true);
        assert_eq!(p.look(anna(), start), (None, NO_MEDIA));
        assert_eq!(p.phase(), Phase::Connecting);
        p.media = true;
        p.look(anna(), start + secs(1));
        p.media = false;
        assert_eq!(p.look(anna(), start + secs(100)), (None, NO_MEDIA));
        assert_eq!(p.phase(), Phase::Interrupted);
        p.media = true;
        p.look(anna(), start + secs(110));
        // The time goes on from the first word.
        assert_eq!(
            (p.phase(), p.since),
            (Phase::Talking, Some(start + secs(1)))
        );
        p.media = false;
        p.look(anna(), start + secs(200));
        let end = start + secs(200) + NO_MEDIA;
        assert_eq!(p.look(anna(), end).0, Some(Ending::Lost));
    }

    #[test]
    fn the_camera_needs_the_user_and_somebody_to_see_it() {
        let start = Instant::now();
        let mut p = Progress::new("Familie".into(), false);
        p.look(anna(), start);
        assert_eq!(p.camera(), CameraState::Off);

        let mut p = Progress::new("Familie".into(), false);
        p.want_camera(true);
        p.look(vec![], start);
        assert!(!p.camera_may_be_on());
        assert_eq!(p.camera(), CameraState::Later);
        p.look(anna(), start);
        assert_eq!((p.camera(), p.camera_may_be_on()), (CameraState::On, true));
        // Everybody leaves, and an hour later somebody comes.
        p.look(vec![], start + secs(60));
        assert_eq!(p.camera(), CameraState::Off);
        p.look(anna(), start + secs(3600));
        assert!(!p.camera_may_be_on());

        p.want_camera(true);
        p.camera_failed();
        assert_eq!(p.camera(), CameraState::Broken);
        assert!(!p.camera_may_be_on());
    }

    #[test]
    fn a_group_goes_on_when_the_others_leave() {
        let start = Instant::now();
        let mut p = Progress::new("Familie".into(), false);
        p.media = true;
        assert_eq!(p.look(vec![], start), (None, NEVER));
        assert_eq!(p.phase(), Phase::Waiting);
        p.look(anna(), start);
        assert_eq!(p.phase(), Phase::Talking);
        assert_eq!(p.look(vec![], start + secs(1)), (None, NEVER));
        assert_eq!(p.phase(), Phase::Waiting);
    }
}
