//! Calling somebody and being called (MSC4075), and declining (MSC4310). The rules
//! are in `types.ts` and `MatrixRTCSession.ts` in matrix-js-sdk.

use std::time::Duration;

use p4m_client::api::Result;
use p4m_client::client::Client;
use p4m_client::room::{Event, Room};
use p4m_client::signal::{DECLINE, NOTIFICATION, Signal};
use ruma::{OwnedRoomId, RoomId, TransactionId};
use serde_json::{Value, json};

use crate::member::{Intent, SLOT, members};
use crate::now;

/// How long it rings, as in Element Call.
const RINGS: Duration = Duration::from_secs(90);
/// Nobody can make it ring longer.
const MAX_RINGS: Duration = Duration::from_secs(2 * 60);
/// The clock of the caller may be this much ahead of the server's.
const MAX_AHEAD: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// It rings, as in a chat with one person.
    Ring,
    /// Only a message that a call has started, as in larger rooms.
    Message,
}

/// Tell the others in the room about our call. `membership` is the event ID of
/// [`crate::presence::Presence::event_id`]. Only the first one in a call does this.
/// Returns the event ID, which a decline refers to.
pub fn call(
    client: &Client,
    room: &RoomId,
    membership: &str,
    kind: Kind,
    intent: Intent,
) -> Result<String> {
    // Otherwise it would be over sooner on the server than for the others.
    let sticky = RINGS + MAX_AHEAD;
    let content = notification(membership, kind, intent, now());
    let transaction = TransactionId::new();
    client.send_sticky_event(
        room,
        NOTIFICATION,
        &content,
        transaction.as_str(),
        Some(sticky),
    )
}

fn notification(membership: &str, kind: Kind, intent: Intent, now: u64) -> Value {
    json!({
        "slot_id": SLOT,
        "msc4354_sticky_key": SLOT,
        "m.mentions": {"user_ids": [], "room": true},
        "notification_type": match kind {
            Kind::Ring => "ring",
            Kind::Message => "notification",
        },
        "m.call.intent": intent.as_str(),
        "m.relates_to": {"rel_type": "m.reference", "event_id": membership},
        "sender_ts": now,
        "lifetime": RINGS.as_millis() as u64,
    })
}

/// Somebody calls us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub room: OwnedRoomId,
    /// The event ID of the notification.
    pub id: String,
    pub caller: String,
    pub kind: Kind,
    pub intent: Intent,
    /// In milliseconds since 1970.
    pub until: u64,
}

/// Look whether somebody calls us. Asks the server for the rights of the caller if
/// they call everybody in the room.
pub fn hear(client: &Client, signal: &Signal) -> Result<Option<Call>> {
    let Signal::Room(room, event) = signal else {
        return Ok(None);
    };
    let Some((call, personal)) = read(room, event, client.user().as_str(), now()) else {
        return Ok(None);
    };
    let goes_on = client.with_room(room, |r| !call.is_over(r, client.user().as_str(), now()));
    if goes_on != Some(true) || !personal && !may_call_all(client, room, &call.caller)? {
        return Ok(None);
    }
    Ok(Some(call))
}

/// The call, and whether it is for us and not for everybody.
fn read(room: &RoomId, event: &Event, own_user: &str, now: u64) -> Option<(Call, bool)> {
    let content = &event.content;
    if event.kind != NOTIFICATION || event.sender == own_user {
        return None;
    }
    // Older clients do not say which slot they mean. There is only one.
    if content
        .get("slot_id")
        .is_some_and(|s| s != SLOT && s != "m.call#room")
    {
        return None;
    }
    let users = content
        .pointer("/m.mentions/user_ids")
        .and_then(Value::as_array);
    let personal = users.is_some_and(|users| users.iter().any(|u| u == own_user));
    if !personal && content.pointer("/m.mentions/room") != Some(&Value::Bool(true)) {
        return None;
    }
    let sent = content.get("sender_ts")?.as_u64()?;
    let lifetime = content.get("lifetime")?.as_u64()?;
    let ahead = sent.saturating_sub(event.origin_server_ts) > MAX_AHEAD.as_millis() as u64;
    let from = if ahead { event.origin_server_ts } else { sent };
    let until = from.saturating_add(lifetime);
    let until = until.min(now + MAX_RINGS.as_millis() as u64);
    let call = Call {
        room: room.to_owned(),
        id: event.event_id.clone(),
        caller: event.sender.clone(),
        kind: match content.get("notification_type").and_then(Value::as_str) {
            Some("ring") => Kind::Ring,
            _ => Kind::Message,
        },
        intent: Intent::read(content).unwrap_or(Intent::Audio),
        until,
    };
    (until > now).then_some((call, personal))
}

/// Not everybody may wake a whole room (`notifications.room` in the power levels).
fn may_call_all(client: &Client, room: &RoomId, user: &str) -> Result<bool> {
    let creator = client.with_room(room, |r| r.creators.iter().any(|c| c == user));
    if creator == Some(true) {
        return Ok(true);
    }
    let levels = client.state(room, "m.room.power_levels", "")?;
    Ok(has_level(&levels, user))
}

fn has_level(levels: &Value, user: &str) -> bool {
    let number = |value: Option<&Value>| value.and_then(Value::as_i64);
    let level = number(levels.get("users").and_then(|u| u.get(user)));
    let level = level.or(number(levels.get("users_default"))).unwrap_or(0);
    let needed = number(levels.pointer("/notifications/room")).unwrap_or(50);
    level >= needed
}

impl Call {
    /// Whether it stops ringing: nobody answered, the caller gave up, or another
    /// device of ours has taken the call. For declining see [`declined`].
    pub fn is_over(&self, room: &Room, own_user: &str, now: u64) -> bool {
        let members = members(room, now);
        // The caller can be missing from the list of the room, which the sync fills
        // with those who write. They have just called.
        let calls = room.call_members().any(|e| e.sender == self.caller);
        now >= self.until || !calls || members.iter().any(|m| m.user == own_user)
    }

    /// Do not take the call. Our other devices stop ringing too.
    pub fn decline(&self, client: &Client) -> Result<()> {
        let content = json!({
            "m.relates_to": {"rel_type": "m.reference", "event_id": self.id},
            "msc4354_sticky_key": self.id,
        });
        let transaction = TransactionId::new();
        client.send_sticky_event(
            &self.room,
            DECLINE,
            &content,
            transaction.as_str(),
            Some(MAX_RINGS),
        )?;
        Ok(())
    }
}

/// Who declines the call with this notification.
pub fn declined<'a>(signal: &'a Signal, notification: &str) -> Option<&'a str> {
    let Signal::Room(_, event) = signal else {
        return None;
    };
    let relation = event.content.get("m.relates_to")?;
    let refers = relation.get("rel_type")? == "m.reference"
        && relation.get("event_id")?.as_str()? == notification;
    (event.kind == DECLINE && refers).then_some(&*event.sender)
}

#[cfg(test)]
mod tests {
    use ruma::room_id;

    use super::*;
    use crate::member::tests::{event, joined, membership};

    const ANNA: &str = "@anna:b.org";
    const OWN: &str = "@display:b.org";

    fn called(change: impl FnOnce(&mut Value)) -> Event {
        let mut content = notification("$m", Kind::Ring, Intent::Video, 1_000_000);
        change(&mut content);
        event(json!({
            "type": NOTIFICATION, "sender": ANNA, "event_id": "$n",
            "origin_server_ts": 1_000_100, "content": content,
        }))
    }

    fn hear(event: &Event, now: u64) -> Option<(Call, bool)> {
        read(room_id!("!r:b.org"), event, OWN, now)
    }

    #[test]
    fn a_call_rings_for_90_seconds() {
        let event = called(|_| {});
        let (call, personal) = hear(&event, 1_000_200).unwrap();
        assert_eq!((call.kind, call.intent), (Kind::Ring, Intent::Video));
        assert_eq!((call.until, personal), (1_090_000, false));
        assert!(hear(&event, 1_090_000).is_none());
        // Our own call, from another device.
        assert!(read(room_id!("!r:b.org"), &event, ANNA, 1_000_200).is_none());
    }

    #[test]
    fn nobody_can_make_it_ring_forever() {
        let event = called(|c| c["lifetime"] = 999_999_999.into());
        assert_eq!(hear(&event, 1_000_200).unwrap().0.until, 1_120_200);
        // A wrong clock counts from the time of the server.
        let event = called(|c| c["sender_ts"] = 2_000_000.into());
        assert_eq!(hear(&event, 1_000_200).unwrap().0.until, 1_090_100);
    }

    #[test]
    fn only_who_is_meant_is_called() {
        let event = called(|c| c["m.mentions"] = json!({"user_ids": [OWN]}));
        assert!(hear(&event, 1_000_200).unwrap().1);
        let event = called(|c| c["m.mentions"] = json!({"user_ids": ["@ben:b.org"]}));
        assert!(hear(&event, 1_000_200).is_none());
        let event = called(|c| c["slot_id"] = "m.call#other".into());
        assert!(hear(&event, 1_000_200).is_none());
    }

    #[test]
    fn calling_a_whole_room_needs_the_right() {
        assert!(!has_level(&json!({}), ANNA));
        assert!(has_level(&json!({"users": {ANNA: 50}}), ANNA));
        assert!(has_level(&json!({"notifications": {"room": 0}}), ANNA));
        assert!(!has_level(
            &json!({"users": {ANNA: 50}, "notifications": {"room": 60}}),
            ANNA
        ));
    }

    #[test]
    fn it_stops_when_the_caller_gives_up_or_we_answer_elsewhere() {
        let (call, _) = hear(&called(|_| {}), 1_000_200).unwrap();
        let mut room = Room::default();
        let now = 1_000_300;
        assert!(call.is_over(&room, OWN, now));
        room.set_state(&membership(ANNA, "A", 1_000_000));
        assert!(!call.is_over(&room, OWN, now));
        assert!(call.is_over(&room, OWN, call.until));
        room.set_state(&joined(OWN));
        room.set_state(&membership(OWN, "PHONE", 1_000_200));
        assert!(call.is_over(&room, OWN, now));
    }

    #[test]
    fn a_decline_belongs_to_one_call() {
        let decline = Signal::Room(
            room_id!("!r:b.org").to_owned(),
            event(json!({
                "type": DECLINE, "sender": ANNA,
                "content": {"m.relates_to": {"rel_type": "m.reference", "event_id": "$n"}},
            })),
        );
        assert_eq!(declined(&decline, "$n"), Some(ANNA));
        assert_eq!(declined(&decline, "$other"), None);
    }
}
