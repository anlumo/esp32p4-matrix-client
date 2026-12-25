//! The keys for sound and picture. Every device has its own key and sends it to the
//! others in the call, encrypted for each of them (`RTCEncryptionManager.ts` and
//! `ToDeviceKeyTransport.ts` in matrix-js-sdk).

use std::sync::Arc;
use std::time::Duration;

use log::{info, warn};
use p4m_client::api::Result;
use p4m_client::client::Client;
use p4m_client::room::Event;
use p4m_client::signal::{MEDIA_KEY, Signal};
use ruma::serde::Base64;
use ruma::{OwnedDeviceId, OwnedRoomId, OwnedUserId, UserId};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::member::{Member, Own};
use crate::retry_after;

/// Between sending a new key and using it, so that the others have it first. The
/// time of Element Call.
const USE_AFTER: Duration = Duration::from_secs(5);
/// Somebody new gets the current key if it is not older than this. Otherwise a new
/// one is made, so that they cannot listen to what was recorded before.
const KEEP: Duration = Duration::from_secs(10);
/// Until a device that could not be reached is tried again.
const AGAIN: Duration = Duration::from_secs(5);
/// The others may send as many keys as they like. We remember the latest ones.
const MAX_KEYS: usize = 8;
const MAX_SENDERS: usize = 64;

/// A secret, so there is no `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct Key(Zeroizing<Vec<u8>>);

impl Key {
    fn random() -> Self {
        let mut key = Zeroizing::new(vec![0; 32]);
        getrandom::fill(&mut key).expect("no random numbers");
        Self(key)
    }

    /// What LiveKit derives its keys from.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// A key to encrypt or decrypt media with from now on.
pub struct News {
    /// Encrypt our own media with it. Otherwise it is for what `user` sends.
    pub own: bool,
    pub user: String,
    pub device: String,
    /// The names of the sender on the LiveKit server.
    pub identities: Vec<String>,
    /// Goes with every piece of media.
    pub index: u8,
    pub key: Key,
}

/// A device that needs our key.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Peer {
    user: String,
    device: String,
    /// Another time means that it has joined again and has lost our key.
    created: u64,
}

impl Peer {
    fn is_device(&self, other: &Peer) -> bool {
        self.user == other.user && self.device == other.device
    }
}

/// Our own key, and who has it. Without network, for the tests.
struct Outbound {
    key: Key,
    index: u8,
    made: Duration,
    /// Who has this key.
    shared: Vec<Peer>,
    /// Who should have got it. Those left over are tried again.
    tried: Vec<Peer>,
    again: Duration,
    /// The media is encrypted with this key.
    used: bool,
    /// When to begin with that.
    start: Option<Duration>,
}

impl Outbound {
    fn new(up: Duration) -> Self {
        Self {
            key: Key::random(),
            index: 0,
            made: up,
            shared: Vec::new(),
            tried: Vec::new(),
            again: up,
            used: false,
            start: Some(up),
        }
    }

    /// True once, when the key is to be used.
    fn starts(&mut self, up: Duration) -> bool {
        let now = self.start.is_some_and(|start| up >= start);
        if now {
            self.start = None;
            self.used = true;
        }
        now
    }

    /// Who has to get the key now. Makes a new one if somebody left.
    fn plan(&mut self, peers: &[Peer], up: Duration) -> Vec<Peer> {
        if self.start.is_some() {
            // One after the other: the last key is still on its way.
            return Vec::new();
        }
        let again = |s: &Peer| peers.iter().any(|p| p.is_device(s) && p != s);
        self.shared.retain(|s| !again(s));
        self.tried.retain(|s| peers.contains(s));

        let left = self.shared.iter().any(|s| !peers.contains(s));
        let waiting = peers.iter().filter(|p| !self.shared.contains(p));
        let waiting: Vec<Peer> = waiting.cloned().collect();
        let new = waiting.iter().any(|p| !self.tried.contains(p));
        if left || new && up >= self.made + KEEP {
            self.key = Key::random();
            self.index = self.index.wrapping_add(1);
            self.made = up;
            self.shared.clear();
            self.used = false;
            if peers.is_empty() {
                self.start = Some(up);
            }
            self.try_later(peers, up);
            return peers.to_vec();
        }
        if new || !waiting.is_empty() && up >= self.again {
            self.try_later(&waiting, up);
            return waiting;
        }
        Vec::new()
    }

    fn try_later(&mut self, peers: &[Peer], up: Duration) {
        self.tried = peers.to_vec();
        self.again = up + AGAIN;
    }

    /// These have the key now.
    fn sent(&mut self, peers: Vec<Peer>, up: Duration) {
        self.shared.extend(peers);
        if !self.used && self.start.is_none() {
            self.start = Some(up + USE_AFTER);
        }
    }

    /// When there is something to do, even if nobody comes or goes.
    fn next(&self, peers: &[Peer]) -> Option<Duration> {
        let waiting = peers.iter().any(|p| !self.shared.contains(p));
        self.start.or(waiting.then_some(self.again))
    }
}

/// The keys of another device.
struct Inbound {
    user: String,
    device: String,
    id: String,
    /// The key and whether it was handed out.
    keys: Vec<(u8, Key, bool)>,
}

/// What an event with a key says: device, member ID, index, key.
fn read(event: &Event, room: &str, sent_by: Option<&str>) -> Option<(String, String, u8, Key)> {
    let content = &event.content;
    if event.kind != MEDIA_KEY || content.get("room_id")?.as_str()? != room {
        return None;
    }
    let device = content.pointer("/member/claimed_device_id")?.as_str()?;
    if sent_by.is_some_and(|d| d != device) {
        warn!("{} sends a key as another device", event.sender);
        return None;
    }
    // `keys` and `member.id` are the older names.
    let entry = |name: &str| -> Option<(u8, Key)> {
        let entry = content.get(name)?;
        let index = entry.get("index")?.as_u64()?;
        let key = Base64::<ruma::serde::base64::Standard>::parse(entry.get("key")?.as_str()?);
        let key = Zeroizing::new(key.ok()?.into_inner());
        let sensible = (16..=64).contains(&key.len());
        sensible.then_some((u8::try_from(index).ok()?, Key(key)))
    };
    let (index, key) = entry("media_key").or_else(|| entry("keys"))?;
    let id = content.get("member_id");
    let id = id.or_else(|| content.pointer("/member/id"));
    let id = match id {
        Some(id) => id.as_str()?.to_string(),
        None => crate::member::member_id(&event.sender, device),
    };
    Some((device.into(), id, index, key))
}

/// The keys of a call.
pub struct MediaKeys {
    client: Arc<Client>,
    room: OwnedRoomId,
    own: Own,
    /// `None` in a room without encryption, whose calls have none either.
    outbound: Option<Outbound>,
    inbound: Vec<Inbound>,
}

impl MediaKeys {
    /// Gets the member list of the room: only who is in there may have a key.
    pub fn new(client: Arc<Client>, room: OwnedRoomId, own: Own, up: Duration) -> Result<Self> {
        client.load_members(&room)?;
        let encrypted = client.is_encrypted(&room)?;
        Ok(Self {
            client,
            room,
            own,
            outbound: encrypted.then(|| Outbound::new(up)),
            inbound: Vec::new(),
        })
    }

    /// Take in what was sent, send what is due, and return the keys to use from now
    /// on and how long there is nothing to do. `up` is any clock that never jumps;
    /// `members` are the devices in the call.
    pub fn step(
        &mut self,
        signals: &[Signal],
        members: &[Member],
        up: Duration,
    ) -> (Vec<News>, Duration) {
        let Some(outbound) = &mut self.outbound else {
            return (Vec::new(), Duration::MAX);
        };
        let mut news = Vec::new();
        let mut use_own = |outbound: &mut Outbound| {
            if outbound.starts(up) {
                info!("our media key is number {} now", outbound.index);
                news.push(News {
                    own: true,
                    user: self.own.user.clone(),
                    device: self.own.device.clone(),
                    identities: self.own.identities(),
                    index: outbound.index,
                    key: outbound.key.clone(),
                });
            }
        };
        let others = members
            .iter()
            .filter(|m| !m.is(&self.own.user, &self.own.device));
        let peers: Vec<Peer> = others
            .clone()
            .map(|m| Peer {
                user: m.user.clone(),
                device: m.device.clone(),
                created: m.created,
            })
            .collect();

        use_own(outbound);
        let to = outbound.plan(&peers, up);
        use_own(outbound);
        if !to.is_empty() {
            match send(&self.client, &self.room, &self.own, outbound, &to) {
                Ok(reached) => outbound.sent(reached, up),
                Err(e) => {
                    warn!("media key not sent: {e}");
                    if let Some(wait) = retry_after(&e) {
                        outbound.again = up + wait;
                    }
                }
            }
        }
        let next = outbound.next(&peers);
        let next = next.map_or(Duration::MAX, |next| next.saturating_sub(up));

        for signal in signals {
            if let Signal::Device(device, event) = signal {
                receive(
                    &mut self.inbound,
                    &self.room,
                    device.as_deref().map(|d| d.as_str()),
                    event,
                );
            }
        }
        hand_out(&mut self.inbound, others, &mut news);
        (news, next)
    }
}

/// Returns who could be reached.
fn send(
    client: &Client,
    room: &OwnedRoomId,
    own: &Own,
    outbound: &Outbound,
    to: &[Peer],
) -> Result<Vec<Peer>> {
    let content = content(room.as_str(), own, outbound.index, &outbound.key);
    let devices: Vec<(OwnedUserId, OwnedDeviceId)> = to
        .iter()
        .filter_map(|p| Some((UserId::parse(&p.user).ok()?, p.device.as_str().into())))
        .collect();
    let missing = client.send_to_devices(&devices, MEDIA_KEY, &content)?;
    for (user, device) in &missing {
        info!("no media key for {user}, {device}");
    }
    info!(
        "media key {} sent to {} of {} devices",
        outbound.index,
        to.len() - missing.len(),
        to.len()
    );
    let reached = |p: &&Peer| !missing.iter().any(|(u, d)| *u == p.user && *d == p.device);
    Ok(to.iter().filter(reached).cloned().collect())
}

fn content(room: &str, own: &Own, index: u8, key: &Key) -> Value {
    let key = Base64::<ruma::serde::base64::Standard, _>::new(key.as_bytes()).encode();
    let entry = json!({"index": index, "key": key});
    json!({
        "room_id": room,
        "member_id": own.id(),
        "media_key": entry,
        // The same again with the names that older clients know.
        "keys": entry,
        "member": {"claimed_device_id": own.device, "id": own.id()},
    })
}

fn receive(inbound: &mut Vec<Inbound>, room: &OwnedRoomId, sent_by: Option<&str>, event: &Event) {
    let Some((device, id, index, key)) = read(event, room.as_str(), sent_by) else {
        return;
    };
    info!("media key {index} of {}, {device}", event.sender);
    let known = |i: &Inbound| i.user == event.sender && i.device == device && i.id == id;
    let at = inbound.iter().position(known).unwrap_or_else(|| {
        if inbound.len() == MAX_SENDERS {
            inbound.remove(0);
        }
        inbound.push(Inbound {
            user: event.sender.clone(),
            device,
            id,
            keys: Vec::new(),
        });
        inbound.len() - 1
    });
    let keys = &mut inbound[at].keys;
    keys.retain(|(i, ..)| *i != index);
    if keys.len() == MAX_KEYS {
        keys.remove(0);
    }
    keys.push((index, key, false));
}

/// A key can be faster than the event that says who it belongs to. It waits.
fn hand_out<'a>(
    inbound: &mut [Inbound],
    members: impl Iterator<Item = &'a Member>,
    news: &mut Vec<News>,
) {
    for member in members {
        let theirs = inbound
            .iter_mut()
            .filter(|i| member.is(&i.user, &i.device) && member.id == i.id);
        for (index, key, handed_out) in theirs.flat_map(|i| &mut i.keys) {
            if !std::mem::replace(handed_out, true) {
                news.push(News {
                    own: false,
                    user: member.user.clone(),
                    device: member.device.clone(),
                    identities: member.identities(),
                    index: *index,
                    key: key.clone(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::member::tests::{event, membership, own};

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn peer(name: &str, created: u64) -> Peer {
        Peer {
            user: name.into(),
            device: "D".into(),
            created,
        }
    }

    /// Our key, in use, that these have.
    fn shared_with(peers: &[Peer]) -> Outbound {
        let mut out = Outbound::new(secs(0));
        assert!(out.starts(secs(0)));
        let to = out.plan(peers, secs(0));
        assert_eq!(to, peers);
        out.sent(to, secs(0));
        out
    }

    #[test]
    fn the_first_key_is_used_at_once_and_sent_to_all() {
        let peers = [peer("anna", 1), peer("ben", 2)];
        let mut out = shared_with(&peers);
        assert_eq!((out.index, out.start), (0, None));
        assert!(out.plan(&peers, secs(1)).is_empty());
        assert_eq!(out.next(&peers), None);
    }

    #[test]
    fn who_comes_soon_gets_the_same_key() {
        let (anna, ben) = (peer("anna", 1), peer("ben", 2));
        let mut out = shared_with(std::slice::from_ref(&anna));
        assert_eq!(out.plan(&[anna, ben.clone()], secs(9)), [ben]);
        assert_eq!(out.index, 0);
    }

    #[test]
    fn who_comes_later_gets_a_new_key() {
        let peers = [peer("anna", 1), peer("ben", 2)];
        let mut out = shared_with(&peers[..1]);
        let old = out.key.clone();
        assert_eq!(out.plan(&peers, secs(10)), peers);
        assert_eq!(out.index, 1);
        assert!(out.key != old);
    }

    #[test]
    fn a_new_key_is_used_five_seconds_after_somebody_left() {
        let peers = [peer("anna", 1), peer("ben", 2)];
        let mut out = shared_with(&peers);
        let to = out.plan(&peers[..1], secs(3));
        assert_eq!((to.as_slice(), out.index), (&peers[..1], 1));
        out.sent(to, secs(3));
        assert_eq!(out.next(&peers[..1]), Some(secs(8)));
        assert!(!out.starts(secs(7)));
        // Meanwhile the next one leaves. That has to wait.
        assert!(out.plan(&[], secs(7)).is_empty());
        assert!(out.starts(secs(8)));
        assert!(out.plan(&[], secs(8)).is_empty());
        assert_eq!(out.index, 2);
        // Nobody has to get it first.
        assert!(out.starts(secs(8)));
    }

    #[test]
    fn who_joins_again_gets_the_key_again() {
        let mut out = shared_with(&[peer("anna", 1)]);
        let anna = [peer("anna", 5)];
        assert_eq!(out.plan(&anna, secs(4)), anna);
        assert_eq!(out.index, 0);
    }

    #[test]
    fn an_unreachable_device_is_no_reason_for_new_keys() {
        let peers = [peer("anna", 1), peer("ben", 2)];
        let mut out = Outbound::new(secs(0));
        out.starts(secs(0));
        out.plan(&peers, secs(0));
        out.sent(vec![peers[0].clone()], secs(0));
        assert!(out.plan(&peers, secs(1)).is_empty());
        assert_eq!(out.next(&peers), Some(AGAIN));
        for time in [5, 10, 15, 60] {
            assert_eq!(out.plan(&peers, secs(time)), [peers[1].clone()]);
        }
        assert_eq!(out.index, 0);
    }

    #[test]
    fn a_new_key_that_did_not_get_out_is_tried_again() {
        let peers = [peer("anna", 1), peer("ben", 2)];
        let mut out = shared_with(&peers);
        out.plan(&peers[..1], secs(1));
        // No answer from the server. The old key stays in use.
        assert!(!out.used && out.start.is_none());
        let to = out.plan(&peers[..1], secs(6));
        assert_eq!((to.as_slice(), out.index), (&peers[..1], 1));
        out.sent(to, secs(6));
        assert!(out.starts(secs(11)));
    }

    #[test]
    fn the_index_starts_over_after_255() {
        let mut out = shared_with(&[peer("anna", 1)]);
        out.index = 255;
        out.plan(&[], secs(1));
        assert_eq!(out.index, 0);
    }

    fn key_event(content: Value) -> Event {
        event(json!({"type": MEDIA_KEY, "sender": "@anna:b.org", "content": content}))
    }

    #[test]
    fn we_read_what_we_send() {
        let key = Key::random();
        let own = Own {
            user: "@anna:b.org".into(),
            ..own()
        };
        let event = key_event(content("!r", &own, 7, &key));
        let (device, id, index, read_key) = read(&event, "!r", Some("DISPLAY")).unwrap();
        assert_eq!((&*device, id, index), ("DISPLAY", own.id(), 7));
        assert!(read_key == key);
        // For another call, or from another device than it says.
        assert!(read(&event, "!other", None).is_none());
        assert!(read(&event, "!r", Some("OTHER")).is_none());
    }

    #[test]
    fn older_and_broken_keys() {
        let key = "AAAAAAAAAAAAAAAAAAAAAA";
        let content = |entry: Value| json!({"room_id": "!r", "keys": entry, "member": {"claimed_device_id": "A"}});
        let good = key_event(content(json!({"index": 3, "key": key})));
        let (_, id, index, _) = read(&good, "!r", None).unwrap();
        assert_eq!((&*id, index), ("@anna:b.org:A", 3));
        for entry in [
            json!({"index": 256, "key": key}),
            json!({"index": 1, "key": ""}),
            json!({"index": 1}),
            json!([]),
        ] {
            assert!(read(&key_event(content(entry)), "!r", None).is_none());
        }
    }

    #[test]
    fn a_key_waits_for_its_member() {
        let room = OwnedRoomId::try_from("!r:b.org").unwrap();
        let anna = Own {
            user: "@anna:b.org".into(),
            ..own()
        };
        let mut inbound = Vec::new();
        for index in 0..20 {
            let event = key_event(content("!r:b.org", &anna, index, &Key::random()));
            receive(&mut inbound, &room, None, &event);
        }
        let mut news = Vec::new();
        hand_out(&mut inbound, [].iter(), &mut news);
        assert!(news.is_empty());
        let member = [Member::read(&membership("@anna:b.org", "DISPLAY", 1)).unwrap()];
        hand_out(&mut inbound, member.iter(), &mut news);
        let indexes: Vec<u8> = news.iter().map(|n| n.index).collect();
        assert_eq!(indexes, (12..20).collect::<Vec<u8>>());
        assert_eq!(news[0].identities, member[0].identities());
        // Only once.
        news.clear();
        hand_out(&mut inbound, member.iter(), &mut news);
        assert!(news.is_empty());
    }
}
