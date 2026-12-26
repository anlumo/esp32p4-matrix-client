//! Whom of the others to show. Without network and tasks.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Whoever is shown may be silent for this long before somebody else takes the place.
const SILENT: Duration = Duration::from_secs(2);
/// Only somebody who speaks for this long is shown, not after every "yes".
const LONG: Duration = Duration::from_millis(1500);
/// A shorter break does not end a speech.
const BREAK: Duration = Duration::from_secs(1);
/// After this long, a picture is better than the name of somebody who says nothing.
const NAME_ONLY: Duration = Duration::from_secs(5);

struct Person {
    /// The tracks of their camera and microphone.
    tracks: Vec<String>,
    /// That of the camera while it is on.
    video: Option<String>,
    /// When the speech began, and when it ended if it did.
    began: Option<Instant>,
    ended: Option<Instant>,
    came: Instant,
}

impl Person {
    fn speaks(&self) -> bool {
        self.began.is_some() && self.ended.is_none()
    }

    fn is_silent_since(&self) -> Option<Instant> {
        match self.speaks() {
            true => None,
            false => Some(self.ended.unwrap_or(self.came)),
        }
    }
}

/// Everybody by their identity on the server.
#[derive(Default)]
pub(super) struct Stage {
    people: BTreeMap<String, Person>,
    shown: Option<String>,
}

impl Stage {
    /// This track is there. `video`: it is a camera that is on.
    pub fn track(&mut self, identity: &str, id: &str, camera: bool, video: bool, now: Instant) {
        let person = self
            .people
            .entry(identity.into())
            .or_insert_with(|| Person {
                tracks: Vec::new(),
                video: None,
                began: None,
                ended: None,
                came: now,
            });
        if !person.tracks.iter().any(|t| t == id) {
            person.tracks.push(id.into());
        }
        if camera {
            person.video = video.then(|| id.into());
        }
    }

    pub fn gone(&mut self, id: &str) {
        for person in self.people.values_mut() {
            person.tracks.retain(|t| t != id);
            person.video.take_if(|video| video == id);
        }
        self.people.retain(|_, person| !person.tracks.is_empty());
    }

    pub fn speaks(&mut self, identity: &str, on: bool, now: Instant) {
        let Some(person) = self.people.get_mut(identity) else {
            return;
        };
        if !on {
            person.ended = person.speaks().then_some(now).or(person.ended);
        } else if !person.speaks() {
            let goes_on = person.ended.is_some_and(|ended| now - ended < BREAK);
            person.began = person.began.filter(|_| goes_on).or(Some(now));
            person.ended = None;
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn has_videos(&self) -> bool {
        self.people.values().any(|person| person.video.is_some())
    }

    /// Who is shown from now on: the identity and the track of the video, if there is one.
    pub fn choose(&mut self, now: Instant) -> Option<(String, Option<String>)> {
        let shown = self.shown.as_ref().and_then(|id| self.people.get(id));
        let next = match shown {
            Some(shown) => self.successor(shown, now),
            // Whoever speaks, then whoever can be seen, then whoever came first.
            None => {
                let rank = |p: &Person| (!p.speaks(), p.video.is_none(), p.came);
                let first = self.people.iter().min_by_key(|(_, person)| rank(person));
                first.map(|(id, _)| id.clone())
            }
        };
        if next.is_some() || shown.is_none() {
            self.shown = next;
        }
        let shown = self.shown.clone()?;
        let video = self.people[&shown].video.clone();
        Some((shown, video))
    }

    /// Who takes the place of `shown` now.
    fn successor(&self, shown: &Person, now: Instant) -> Option<String> {
        let silent = now - shown.is_silent_since()?;
        if silent < SILENT {
            return None;
        }
        let speech = |person: &Person| person.began.filter(|began| now - *began >= LONG);
        let speakers = self.people.iter().filter(|(_, p)| p.speaks());
        let speakers = speakers.filter_map(|(id, p)| Some((speech(p)?, id)));
        if let Some((_, id)) = speakers.min() {
            return Some(id.clone());
        }
        if shown.video.is_some() || silent < NAME_ONLY {
            return None;
        }
        let mut people = self.people.iter();
        people
            .find(|(_, p)| p.video.is_some())
            .map(|(id, _)| id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn millis(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Anna, Ben and Clara with their cameras on.
    fn three(now: Instant) -> Stage {
        let mut stage = Stage::default();
        for name in ["anna", "ben", "clara"] {
            stage.track(name, &format!("{name}-sound"), false, false, now);
            stage.track(name, &format!("{name}-video"), true, true, now);
        }
        stage
    }

    fn shown(stage: &mut Stage, now: Instant) -> String {
        stage.choose(now).unwrap().0
    }

    #[test]
    fn a_short_word_does_not_change_the_picture() {
        let start = Instant::now();
        let mut stage = three(start);
        assert_eq!(shown(&mut stage, start), "anna");
        let mut now = start + millis(10_000);
        for _ in 0..5 {
            stage.speaks("ben", true, now);
            assert_eq!(shown(&mut stage, now + millis(900)), "anna");
            stage.speaks("ben", false, now + millis(900));
            assert_eq!(shown(&mut stage, now + millis(2500)), "anna");
            now += millis(3000);
        }
    }

    #[test]
    fn whoever_speaks_is_shown() {
        let start = Instant::now();
        let mut stage = three(start);
        assert_eq!(shown(&mut stage, start), "anna");
        let now = start + millis(10_000);
        // A break in the speech does not matter.
        stage.speaks("ben", true, now);
        stage.speaks("ben", false, now + millis(800));
        stage.speaks("ben", true, now + millis(1200));
        assert_eq!(shown(&mut stage, now + millis(1400)), "anna");
        assert_eq!(shown(&mut stage, now + millis(1500)), "ben");
        // Two at once: the one who has the place keeps it.
        stage.speaks("clara", true, now + millis(2000));
        assert_eq!(shown(&mut stage, now + millis(9000)), "ben");
        stage.speaks("ben", false, now + millis(9000));
        assert_eq!(shown(&mut stage, now + millis(10_900)), "ben");
        assert_eq!(shown(&mut stage, now + millis(11_000)), "clara");
        // Nobody speaks, so nothing changes.
        stage.speaks("clara", false, now + millis(12_000));
        assert_eq!(shown(&mut stage, now + millis(60_000)), "clara");
    }

    #[test]
    fn cameras_go_on_and_off() {
        let start = Instant::now();
        let mut stage = three(start);
        let video = stage.choose(start).unwrap();
        assert_eq!(video, ("anna".into(), Some("anna-video".into())));
        stage.track("anna", "anna-video", true, false, start);
        // Her name for a moment, then somebody whom one can see.
        assert_eq!(stage.choose(start), Some(("anna".into(), None)));
        assert_eq!(shown(&mut stage, start + millis(4900)), "anna");
        assert_eq!(shown(&mut stage, start + millis(5000)), "ben");
        // But whoever speaks is shown without a picture too.
        stage.speaks("anna", true, start + millis(6000));
        assert_eq!(shown(&mut stage, start + millis(7500)), "anna");
        assert_eq!(shown(&mut stage, start + millis(60_000)), "anna");
        assert!(stage.has_videos());
    }

    #[test]
    fn people_leave() {
        let start = Instant::now();
        let mut stage = three(start);
        assert_eq!(shown(&mut stage, start), "anna");
        stage.speaks("clara", true, start);
        stage.gone("anna-video");
        assert_eq!(shown(&mut stage, start), "anna");
        stage.gone("anna-sound");
        assert_eq!(shown(&mut stage, start), "clara");
        for track in ["ben-video", "ben-sound", "clara-sound", "clara-video"] {
            stage.gone(track);
        }
        assert_eq!(stage.choose(start), None);
        assert!(!stage.has_videos());
    }
}
