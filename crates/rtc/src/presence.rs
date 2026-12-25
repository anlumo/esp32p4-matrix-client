//! Keeps this device in the call: writes the membership, renews it, and has the
//! server take it back when nobody renews it any more, for example because the power
//! is gone (MSC4140, `MembershipManager.ts` in matrix-js-sdk).

use std::sync::Arc;
use std::time::Duration;

use log::{info, warn};
use p4m_client::api::{Error, Result};
use p4m_client::client::Client;
use p4m_client::room::CALL_MEMBER;
use ruma::OwnedRoomId;
use ruma::api::client::delayed_events::update_delayed_event::UpdateAction;
use serde_json::{Value, json};

use crate::member::{EXPIRES, Member, Own};
use crate::{RETRY, retry_after};

// Mostly the times of Element Call (`sdk/src/config.ts`), for a client that renews its leave
// event itself.
/// After this time without a sign of life the server takes the membership back. Element
/// Call has 18 s, but the display needs up to 5 s to be back in the WiFi. In a chat of two
/// the other side hangs up when we are taken out.
const LEAVE_AFTER: Duration = Duration::from_secs(30);
const RENEW: Duration = Duration::from_secs(4);
/// A renewal without an answer is tried again soon.
const RENEW_TIMEOUT: Duration = Duration::from_secs(2);
/// The membership itself is prolonged this often, long before it expires.
const PROLONG: Duration = Duration::from_secs(60 * 60 - 5);

/// The sync brings our own event back within this time, or something is wrong.
const SEEN_AFTER: Duration = Duration::from_secs(30);

/// The requests, apart from the network for the tests.
pub trait Server {
    /// Write the membership; empty content leaves. Returns the event ID.
    fn set(&self, content: &Value) -> Result<String>;
    /// Have the server leave after this time. `None` if it cannot do that.
    fn leave_later(&self, delay: Duration) -> Result<Option<String>>;
    fn update(&self, delay_id: &str, action: UpdateAction, timeout: Duration) -> Result<()>;
}

/// The membership as a state event of a room.
pub struct InState {
    pub client: Arc<Client>,
    pub room: OwnedRoomId,
    pub key: String,
}

impl Server for InState {
    fn set(&self, content: &Value) -> Result<String> {
        self.client
            .send_state(&self.room, CALL_MEMBER, &self.key, content)
    }

    fn leave_later(&self, delay: Duration) -> Result<Option<String>> {
        if !self.client.has_delayed_events() {
            return Ok(None);
        }
        self.client
            .send_delayed_state(&self.room, CALL_MEMBER, &self.key, &json!({}), delay)
            .map(Some)
    }

    fn update(&self, delay_id: &str, action: UpdateAction, timeout: Duration) -> Result<()> {
        self.client.update_delayed(delay_id, action, timeout)
    }
}

/// The leave event that waits on the server.
struct Leave {
    id: String,
    /// When the server sends it.
    at: Duration,
    renew: Duration,
}

struct Joined {
    event_id: String,
    /// The server's time of the first event, as soon as the sync brought it.
    created: Option<u64>,
    since: Duration,
    prolonged: u32,
}

pub struct Presence<S> {
    server: S,
    room: String,
    own: Own,
    delay: Duration,
    /// The server takes leave events. Known after the first try.
    delayed: bool,
    leave: Option<Leave>,
    joined: Option<Joined>,
}

impl Presence<InState> {
    pub fn new(client: Arc<Client>, room: OwnedRoomId, own: Own) -> Self {
        let server = InState {
            client,
            key: own.state_key(),
            room: room.clone(),
        };
        Self::with(server, room.to_string(), own)
    }
}

/// The server has already sent the event, or does not know it any more.
fn is_gone(e: &Error) -> bool {
    matches!(e, Error::Server(e) if e.status == 404 || e.status == 409)
}

/// Synapse before 1.157 has the reason in another field.
fn is_too_long(e: &Error) -> bool {
    let Error::Server(e) = e else { return false };
    let body = String::from_utf8_lossy(&e.body);
    e.code.ends_with("DELAY_TOO_LARGE") || body.contains("M_MAX_DELAY_EXCEEDED")
}

impl<S: Server> Presence<S> {
    pub fn with(server: S, room: String, own: Own) -> Self {
        Self {
            server,
            room,
            own,
            delay: LEAVE_AFTER,
            delayed: true,
            leave: None,
            joined: None,
        }
    }

    pub fn own(&self) -> &Own {
        &self.own
    }

    /// The event ID of our membership while we are in the call.
    pub fn event_id(&self) -> Option<&str> {
        self.joined.as_ref().map(|j| &*j.event_id)
    }

    /// Do what is due, and return how long there is nothing to do. `up` is any clock
    /// that never jumps; `seen` are the devices in the call after the last sync.
    ///
    /// Without a network this tries again and again. An error means that the server
    /// does not let us into the call.
    pub fn step(&mut self, up: Duration, seen: &[Member]) -> Result<Duration> {
        match self.try_step(up, seen) {
            Ok(next) => Ok(next.saturating_sub(up)),
            Err(e) => {
                let wait = retry_after(&e).ok_or(e)?;
                Ok(wait)
            }
        }
    }

    fn try_step(&mut self, up: Duration, seen: &[Member]) -> Result<Duration> {
        self.notice(up, seen);
        // Before anything else: this must not be late.
        let due = self.leave.as_ref().is_some_and(|l| up >= l.renew);
        if due {
            self.renew(up)?;
        }
        if self.leave.is_none() && self.delayed {
            self.schedule_leave(up)?;
        }
        if self.joined.is_none() {
            let content = self.own.content(&self.room, EXPIRES, None);
            let event_id = self.server.set(&content)?;
            info!("in the call of {}", self.room);
            self.joined = Some(Joined {
                event_id,
                created: None,
                since: up,
                prolonged: 0,
            });
            // Some servers drop the leave event when the state changes.
            if self.leave.is_some() {
                self.renew(up)?;
                if self.leave.is_none() {
                    self.schedule_leave(up)?;
                }
            }
        }
        let joined = self.joined.as_mut().unwrap();
        let prolong = joined.since + PROLONG * (joined.prolonged + 1);
        if up >= prolong {
            // Counts from the first event, therefore longer every time.
            let expires = EXPIRES * (joined.prolonged + 2);
            let content = self.own.content(&self.room, expires, joined.created);
            joined.event_id = self.server.set(&content)?;
            joined.prolonged += 1;
        }
        let prolong = joined.since + PROLONG * (joined.prolonged + 1);
        Ok(self
            .leave
            .as_ref()
            .map_or(prolong, |l| l.renew.min(prolong)))
    }

    /// Compare with what the sync said.
    fn notice(&mut self, up: Duration, seen: &[Member]) {
        let Some(joined) = &mut self.joined else {
            return;
        };
        let own = seen.iter().find(|m| m.is(&self.own.user, &self.own.device));
        match own {
            // An older event can be from before a restart.
            Some(own) if own.event_id == joined.event_id => joined.created = Some(own.created),
            Some(_) => {}
            None if joined.created.is_some() || up > joined.since + SEEN_AFTER => {
                // The server has sent a leave event: ours after an outage, or that of
                // our last life if the board started again during the call.
                warn!("no longer in the call of {}, joining again", self.room);
                self.joined = None;
            }
            // The sync has not caught up with our joining yet.
            None => {}
        }
    }

    fn schedule_leave(&mut self, up: Duration) -> Result<()> {
        loop {
            match self.server.leave_later(self.delay) {
                Ok(Some(id)) => {
                    self.leave = Some(Leave {
                        id,
                        at: up + self.delay,
                        renew: up + RENEW,
                    });
                    return Ok(());
                }
                Ok(None) => {
                    warn!("the server has no delayed events");
                    self.delayed = false;
                    return Ok(());
                }
                // Shorter ones could not be renewed in time.
                Err(e) if is_too_long(&e) && self.delay / 2 > RENEW => self.delay /= 2,
                Err(e) if retry_after(&e).is_some() => return Err(e),
                Err(e) => {
                    // Better in the call without it than not at all.
                    warn!("no leave event: {e}");
                    self.delayed = false;
                    return Ok(());
                }
            }
        }
    }

    fn renew(&mut self, up: Duration) -> Result<()> {
        let Some(leave) = &mut self.leave else {
            return Ok(());
        };
        let renewed = self
            .server
            .update(&leave.id, UpdateAction::Restart, RENEW_TIMEOUT);
        match renewed {
            Ok(()) => {
                leave.at = up + self.delay;
                leave.renew = up + RENEW;
                Ok(())
            }
            Err(e) if is_gone(&e) => {
                // Sent in time, it has thrown us out. Otherwise it was only dropped.
                if up >= leave.at {
                    warn!("the server took us out of the call");
                    self.joined = None;
                }
                self.leave = None;
                Ok(())
            }
            Err(e) => {
                warn!("leave event not renewed: {e}");
                // The other steps are possible without that.
                leave.renew = up + retry_after(&e).ok_or(e)?;
                Ok(())
            }
        }
    }

    /// Leave the call. If the server does not answer, it takes the membership back a
    /// little later by itself.
    pub fn leave(&mut self) -> Result<()> {
        let joined = self.joined.take().is_some();
        if let Some(leave) = self.leave.take() {
            let action = if joined {
                UpdateAction::Send
            } else {
                UpdateAction::Cancel
            };
            match self.server.update(&leave.id, action, RENEW_TIMEOUT) {
                Ok(()) => return Ok(()),
                Err(e) => info!("leaving with a new event: {e}"),
            }
        }
        if !joined {
            return Ok(());
        }
        for _ in 0..2 {
            match self.server.set(&json!({})) {
                Err(e) if retry_after(&e).is_some() => std::thread::sleep(RETRY),
                result => return result.map(|_| ()),
            }
        }
        self.server.set(&json!({})).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use p4m_client::api::ServerError;

    use super::*;
    use crate::member::tests::{membership, own};

    #[derive(Default)]
    struct Fake {
        log: RefCell<Vec<String>>,
        /// Errors for the next requests, `None` for a success.
        errors: RefCell<VecDeque<Option<Error>>>,
        delayed: bool,
    }

    impl Fake {
        fn answer(&self, what: String) -> Result<String> {
            let mut log = self.log.borrow_mut();
            log.push(what);
            match self.errors.borrow_mut().pop_front().flatten() {
                Some(e) => Err(e),
                None => Ok(format!("${}", log.len())),
            }
        }
    }

    impl Server for &Fake {
        fn set(&self, content: &Value) -> Result<String> {
            let expires = content.get("expires").and_then(Value::as_u64);
            self.answer(match expires {
                Some(ms) => format!("join {} h", ms / 3_600_000),
                None => "leave".into(),
            })
        }

        fn leave_later(&self, delay: Duration) -> Result<Option<String>> {
            if !self.delayed {
                return Ok(None);
            }
            self.answer(format!("later {delay:?}")).map(Some)
        }

        fn update(&self, _: &str, action: UpdateAction, _: Duration) -> Result<()> {
            self.answer(action.to_string()).map(|_| ())
        }
    }

    fn error(status: u16, code: &str) -> Option<Error> {
        Some(Error::Server(ServerError {
            status,
            code: code.into(),
            ..Default::default()
        }))
    }

    fn fake() -> Fake {
        Fake {
            delayed: true,
            ..Default::default()
        }
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn presence(fake: &Fake) -> Presence<&Fake> {
        Presence::with(fake, "!r".into(), own())
    }

    fn done(fake: &Fake) -> Vec<String> {
        fake.log.take()
    }

    /// Our membership as the sync shows it.
    fn seen(presence: &Presence<&Fake>) -> Vec<Member> {
        let mut event = membership("@display:b.org", "DISPLAY", 1000);
        event.event_id = presence.event_id().unwrap().into();
        vec![Member::read(&event).unwrap()]
    }

    #[test]
    fn the_leave_event_comes_first_and_is_renewed() {
        let fake = fake();
        let mut p = presence(&fake);
        assert_eq!(p.step(secs(0), &[]).unwrap(), RENEW);
        assert_eq!(done(&fake), ["later 30s", "join 4 h", "restart"]);
        assert_eq!(p.step(secs(3), &[]).unwrap(), secs(1));
        assert!(done(&fake).is_empty());
        assert_eq!(p.step(secs(4), &[]).unwrap(), RENEW);
        assert_eq!(done(&fake), ["restart"]);
        p.leave().unwrap();
        assert_eq!(done(&fake), ["send"]);
        assert_eq!(p.event_id(), None);
    }

    #[test]
    fn the_membership_is_prolonged_with_its_first_time() {
        let fake = fake();
        let mut p = presence(&fake);
        p.step(secs(0), &[]).unwrap();
        let seen = seen(&p);
        p.step(secs(4), &seen).unwrap();
        done(&fake);
        p.step(secs(3600), &seen).unwrap();
        assert_eq!(done(&fake), ["restart", "join 8 h"]);
        assert_eq!(p.joined.as_ref().unwrap().created, Some(1000));
        // The old event is still what the sync knows. That is no reason to join again.
        p.step(secs(3604), &seen).unwrap();
        assert_eq!(done(&fake), ["restart"]);
    }

    #[test]
    fn a_dropped_leave_event_is_replaced() {
        let fake = fake();
        fake.errors
            .replace([None, None, error(404, "M_NOT_FOUND")].into());
        let mut p = presence(&fake);
        p.step(secs(0), &[]).unwrap();
        assert_eq!(
            done(&fake),
            ["later 30s", "join 4 h", "restart", "later 30s"]
        );
    }

    #[test]
    fn after_an_outage_it_joins_again() {
        let fake = fake();
        let mut p = presence(&fake);
        p.step(secs(0), &[]).unwrap();
        let offline = || Some(Error::Offline("no route".into()));
        fake.errors.replace([offline(), offline()].into());
        assert_eq!(p.step(secs(4), &[]).unwrap(), RETRY);
        assert_eq!(p.step(secs(5), &[]).unwrap(), RETRY);
        done(&fake);
        fake.errors.replace([error(404, "M_NOT_FOUND")].into());
        p.step(secs(30), &[]).unwrap();
        assert_eq!(done(&fake), ["restart", "later 30s", "join 4 h", "restart"]);
    }

    #[test]
    fn it_joins_again_when_something_removed_it() {
        let fake = fake();
        let mut p = presence(&fake);
        p.step(secs(0), &[]).unwrap();
        // The sync does not know about us yet.
        p.step(secs(1), &[]).unwrap();
        p.step(secs(2), &seen(&p)).unwrap();
        done(&fake);
        p.step(secs(3), &[]).unwrap();
        assert_eq!(done(&fake), ["join 4 h", "restart"]);
    }

    #[test]
    fn it_joins_again_when_the_sync_never_shows_it() {
        let fake = fake();
        let mut p = presence(&fake);
        p.step(secs(0), &[]).unwrap();
        p.step(secs(29), &[]).unwrap();
        done(&fake);
        // Joined and removed between two syncs.
        p.step(secs(31), &[]).unwrap();
        assert_eq!(done(&fake), ["join 4 h", "restart"]);
    }

    #[test]
    fn it_works_without_delayed_events() {
        let fake = Fake::default();
        let mut p = presence(&fake);
        assert_eq!(p.step(secs(0), &[]).unwrap(), PROLONG);
        p.leave().unwrap();
        assert_eq!(done(&fake), ["join 4 h", "leave"]);
    }

    #[test]
    fn a_server_can_want_a_shorter_delay() {
        let fake = fake();
        fake.errors
            .replace([error(400, "M_DELAY_TOO_LARGE")].into());
        let mut p = presence(&fake);
        p.step(secs(0), &[]).unwrap();
        assert_eq!(
            done(&fake),
            ["later 30s", "later 15s", "join 4 h", "restart"]
        );
    }

    #[test]
    fn a_refusal_is_an_error_and_an_outage_is_not() {
        let fake = fake();
        fake.errors
            .replace([None, error(403, "M_FORBIDDEN")].into());
        assert!(presence(&fake).step(secs(0), &[]).is_err());
        fake.errors.replace([None, error(502, "")].into());
        assert_eq!(presence(&fake).step(secs(0), &[]).unwrap(), RETRY);
    }
}
