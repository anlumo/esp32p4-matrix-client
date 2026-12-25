//! The devices in a call, as Element Call writes them into the state of the room
//! (`membershipData/session.ts` and `CallMembership.ts` in matrix-js-sdk).

use std::time::Duration;

use p4m_client::room::{CALL_MEMBER, Event, Room};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::transport::Transport;

/// The one call that a room has, by the name the servers for the media use.
pub const SLOT: &str = "m.call#ROOM";

/// A membership counts for this long after `created` unless it says otherwise.
pub const EXPIRES: Duration = Duration::from_secs(4 * 60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    Audio,
    Video,
}

impl Intent {
    /// The names in state events and in notifications.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::Video => "video",
        }
    }

    pub fn read(content: &Value) -> Option<Self> {
        match content.get("m.call.intent")?.as_str()? {
            "audio" | "m.audio" => Some(Self::Audio),
            "video" | "m.video" => Some(Self::Video),
            _ => None,
        }
    }
}

/// A device in the call.
#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub user: String,
    pub device: String,
    /// Names the membership in the events with the media keys.
    pub id: String,
    pub event_id: String,
    /// When it joined, in milliseconds since 1970. Stays when the event is renewed,
    /// so a new value means that the device was gone in between.
    pub created: u64,
    /// When it no longer counts.
    pub expires: u64,
    pub intent: Option<Intent>,
    /// Where it sends its media, best first.
    pub transports: Vec<Transport>,
}

impl Member {
    /// `None` if the event is not a membership of the room's call.
    pub fn read(event: &Event) -> Option<Self> {
        let content = &event.content;
        let text = |field: &str| content.get(field).and_then(Value::as_str);
        if event.kind != CALL_MEMBER || text("application")? != "m.call" {
            return None;
        }
        if !matches!(text("call_id")?, "" | "ROOM")
            || content.pointer("/focus_active/type").is_none()
        {
            return None;
        }
        let device = text("device_id")?;
        let id = text("membershipID").map(String::from);
        let number = |field: &str| content.get(field).and_then(Value::as_u64);
        let created = number("created_ts").unwrap_or(event.origin_server_ts);
        let expires = number("expires").unwrap_or(EXPIRES.as_millis() as u64);
        let transports = content.get("foci_preferred").and_then(Value::as_array);
        let mut transports: Vec<Transport> = transports
            .into_iter()
            .flatten()
            .filter_map(Transport::read)
            .collect();
        transports.sort_by_key(|t| !t.stable);
        Some(Self {
            id: id.unwrap_or_else(|| member_id(&event.sender, device)),
            // The sender is what the server has checked, not the content.
            user: event.sender.clone(),
            device: device.into(),
            event_id: event.event_id.clone(),
            created,
            expires: created.saturating_add(expires),
            intent: Intent::read(content),
            transports,
        })
    }

    pub fn is(&self, user: &str, device: &str) -> bool {
        self.user == user && self.device == device
    }

    /// The names it can have on the LiveKit server. Which one depends on how it got
    /// its token.
    pub fn identities(&self) -> Vec<String> {
        identities(&self.transports, &self.user, &self.device, &self.id)
    }
}

/// The devices in the call, oldest first. Those who left the room do not count.
pub fn members(room: &Room, now: u64) -> Vec<Member> {
    let mut members: Vec<Member> = room
        .call_members()
        .filter_map(Member::read)
        .filter(|m| m.expires > now && room.has_joined(&m.user))
        .collect();
    members.sort_by(|a, b| (&a.user, &a.device, b.created).cmp(&(&b.user, &b.device, a.created)));
    // The newest one of a device counts.
    members.dedup_by(|a, b| a.is(&b.user, &b.device));
    members.sort_by_key(|m| m.created);
    members
}

pub(crate) fn member_id(user: &str, device: &str) -> String {
    format!("{user}:{device}")
}

pub(crate) fn identities(
    transports: &[Transport],
    user: &str,
    device: &str,
    id: &str,
) -> Vec<String> {
    let mut identities = Vec::new();
    if transports.iter().any(|t| t.url.is_some()) {
        let text = json!([user, id]).to_string();
        let hash = Sha256::digest(text.as_bytes());
        identities
            .push(ruma::serde::Base64::<ruma::serde::base64::Standard, _>::new(&hash[..]).encode());
    }
    if transports.iter().any(|t| t.service.is_some()) {
        identities.push(member_id(user, device));
    }
    identities
}

/// This device in the call of a room.
#[derive(Debug, Clone)]
pub struct Own {
    pub user: String,
    pub device: String,
    pub intent: Intent,
    pub transport: Transport,
}

impl Own {
    pub fn id(&self) -> String {
        member_id(&self.user, &self.device)
    }

    /// The names it has on the LiveKit server.
    pub fn identities(&self) -> Vec<String> {
        let transports = std::slice::from_ref(&self.transport);
        identities(transports, &self.user, &self.device, &self.id())
    }

    /// A state key that starts with somebody's user ID may only be used by them, and
    /// only without anything after it. Therefore the underscore.
    pub fn state_key(&self) -> String {
        format!("_{}_{}_m.call", self.user, self.device)
    }

    /// `created` is the time of the first event, when this one renews it.
    pub fn content(&self, room: &str, expires: Duration, created: Option<u64>) -> Value {
        let mut content = json!({
            "application": "m.call",
            "call_id": "",
            "scope": "m.room",
            "device_id": self.device,
            "membershipID": self.id(),
            "expires": expires.as_millis() as u64,
            "m.call.intent": self.intent.as_str(),
            "focus_active": {"type": "livekit", "focus_selection": "multi_sfu"},
            "foci_preferred": [self.transport.content(room)],
        });
        if let Some(created) = created {
            content["created_ts"] = created.into();
        }
        content
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn event(value: Value) -> Event {
        serde_json::from_value(value).unwrap()
    }

    pub(crate) fn own() -> Own {
        Own {
            user: "@display:b.org".into(),
            device: "DISPLAY".into(),
            intent: Intent::Audio,
            transport: Transport {
                url: Some("wss://sfu.b.org".into()),
                service: Some("https://jwt.b.org".into()),
                server_name: None,
                stable: true,
            },
        }
    }

    pub(crate) fn joined(user: &str) -> Event {
        event(json!({
            "type": "m.room.member", "state_key": user, "sender": user,
            "content": {"membership": "join"},
        }))
    }

    pub(crate) fn membership(user: &str, device: &str, time: u64) -> Event {
        let own = Own {
            user: user.into(),
            device: device.into(),
            ..own()
        };
        event(json!({
            "type": CALL_MEMBER, "state_key": own.state_key(), "sender": user,
            "event_id": format!("${user}{time}"), "origin_server_ts": time,
            "content": own.content("!r", EXPIRES, None),
        }))
    }

    /// As Element Web of December 2026 wrote it.
    fn from_element() -> Event {
        event(json!({
            "type": CALL_MEMBER, "sender": "@anna:b.org", "event_id": "$1",
            "state_key": "_@anna:b.org_ABC_m.call", "origin_server_ts": 5000,
            "content": {
                "application": "m.call", "call_id": "", "scope": "m.room", "device_id": "ABC",
                "expires": 14400000, "m.call.intent": "audio",
                "membershipID": "@anna:b.org:ABC",
                "focus_active": {"type": "livekit", "focus_selection": "multi_sfu"},
                "foci_preferred": [{
                    "type": "livekit", "livekit_alias": "!r", "url": "wss://sfu.b.org",
                    "livekit_service_url": "https://jwt.b.org",
                }],
            },
        }))
    }

    #[test]
    fn elements_membership_is_understood() {
        let member = Member::read(&from_element()).unwrap();
        assert!(member.is("@anna:b.org", "ABC"));
        assert_eq!((member.created, member.expires), (5000, 14_405_000));
        assert_eq!(member.intent, Some(Intent::Audio));
        // The hash is what lk-jwt-service makes of `["@anna:b.org","@anna:b.org:ABC"]`.
        assert_eq!(
            member.identities(),
            [
                "7E5knid1As9Nm/X/4tP9Spa5dtXaOVqlPh1i6cX6VB8",
                "@anna:b.org:ABC"
            ]
        );
    }

    #[test]
    fn ours_looks_like_elements() {
        let own = Own {
            user: "@anna:b.org".into(),
            device: "ABC".into(),
            ..own()
        };
        assert_eq!(own.state_key(), from_element().state_key.unwrap());
        assert_eq!(own.content("!r", EXPIRES, None), from_element().content);
        assert_eq!(own.content("!r", EXPIRES, Some(7))["created_ts"], 7);
    }

    #[test]
    fn only_living_memberships_of_people_in_the_room_count() {
        let mut room = Room::default();
        for user in ["@anna:b.org", "@ben:b.org"] {
            room.set_state(&joined(user));
        }
        room.set_state(&membership("@ben:b.org", "B", 2000));
        room.set_state(&membership("@anna:b.org", "A", 1000));
        room.set_state(&membership("@gone:b.org", "G", 1500));
        let users = |room: &Room, now| -> Vec<String> {
            members(room, now).into_iter().map(|m| m.user).collect()
        };
        assert_eq!(users(&room, 3000), ["@anna:b.org", "@ben:b.org"]);
        let four_hours = EXPIRES.as_millis() as u64;
        assert_eq!(users(&room, four_hours + 1500), ["@ben:b.org"]);
    }

    #[test]
    fn a_device_counts_once_with_its_newest_membership() {
        let mut room = Room::default();
        room.set_state(&joined("@anna:b.org"));
        room.set_state(&membership("@anna:b.org", "A", 1000));
        let mut other = membership("@anna:b.org", "A", 2000);
        other.state_key = Some("something else".into());
        room.set_state(&other);
        let members = members(&room, 3000);
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].created, 2000);
    }

    #[test]
    fn foreign_and_broken_events_are_ignored() {
        for (field, value) in [
            ("application", json!("m.other")),
            ("call_id", json!("side room")),
            ("device_id", json!(1)),
            ("focus_active", json!(null)),
        ] {
            let mut event = from_element();
            event.content[field] = value;
            assert_eq!(Member::read(&event), None, "{field}");
        }
    }
}
