//! What is known about a room: name, members, messages. No network and no
//! encryption in here; the client hands in events that are already decrypted.

use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};

/// State event of a device that is in the room's call.
pub const CALL_MEMBER: &str = "org.matrix.msc3401.call.member";

/// Messages kept per room. Older ones can be loaded again.
const MAX_MESSAGES: usize = 300;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Event {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub event_id: String,
    #[serde(default)]
    pub sender: String,
    /// Milliseconds since 1970.
    #[serde(default)]
    pub origin_server_ts: u64,
    #[serde(default)]
    pub content: Value,
    pub state_key: Option<String>,
    pub redacts: Option<String>,
    #[serde(default)]
    pub unsigned: Unsigned,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Unsigned {
    /// Set on our own messages, to find the one that is already on the screen.
    pub transaction_id: Option<String>,
    /// Set when somebody deleted it. Only an empty shell is left then.
    pub redacted_because: Option<IgnoredAny>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Body {
    Text(String),
    /// "/me" messages.
    Emote(String),
    /// From bots.
    Notice(String),
    Image(Box<Image>),
    /// Video, file and so on: the message type and its text.
    Attachment {
        kind: String,
        name: String,
    },
    /// The key is missing. It can still arrive.
    Undecryptable,
}

/// A picture that somebody sent. Everything in here is what they claim.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub name: String,
    pub caption: Option<String>,
    /// Width and height.
    pub size: Option<(u32, u32)>,
    pub file: File,
    /// A smaller one that the sender made, mostly in encrypted rooms.
    pub thumbnail: Option<File>,
}

/// A file on the homeservers.
#[derive(Clone, PartialEq)]
pub struct File {
    /// `mxc://server/id`
    pub url: String,
    /// What is needed to decrypt it (`EncryptedFile`).
    pub secret: Option<Value>,
    /// In bytes.
    pub size: Option<u64>,
}

impl std::fmt::Debug for File {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Not the key.
        let encrypted = self.secret.is_some();
        write!(f, "File({}, encrypted: {encrypted})", self.url)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendState {
    Sent,
    Sending,
    Failed,
}

#[derive(Debug, Clone)]
pub struct Message {
    /// Empty until the server has it.
    pub id: String,
    pub transaction: Option<String>,
    pub sender: String,
    pub time: u64,
    pub body: Body,
    pub edited: bool,
    pub state: SendState,
    /// The event as the server sent it, while it cannot be decrypted.
    pub encrypted: Option<String>,
    pub change: Option<Change>,
}

/// What the user wants of a message of ours that the server does not know yet.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub transaction: String,
    /// The new text, or `None` to delete the message.
    pub body: Option<Body>,
    pub failed: bool,
}

/// A new text for one of our messages, to be sent.
#[derive(Debug, Clone, PartialEq)]
pub struct Edit {
    pub event_id: String,
    pub transaction: String,
    pub body: Body,
}

impl Edit {
    pub fn content(&self) -> Option<Value> {
        let (kind, text) = match &self.body {
            Body::Text(text) => ("m.text", text),
            Body::Emote(text) => ("m.emote", text),
            _ => return None,
        };
        Some(json!({
            // For clients that do not know edits.
            "msgtype": kind,
            "body": format!("* {text}"),
            "m.new_content": {"msgtype": kind, "body": text},
            "m.relates_to": {"rel_type": "m.replace", "event_id": self.event_id},
            // Whoever is named in there has been told already.
            "m.mentions": {},
        }))
    }
}

impl Message {
    /// What to show: a new text already while it is on its way.
    pub fn shown(&self) -> &Body {
        let new = self.change.as_ref().and_then(|c| c.body.as_ref());
        new.unwrap_or(&self.body)
    }

    /// The text, if it is something that can be edited here.
    pub fn text(&self) -> Option<&str> {
        match &self.body {
            Body::Text(text) | Body::Emote(text) => Some(text),
            _ => None,
        }
    }

    fn has_change(&self, transaction: &str) -> bool {
        let change = self.change.as_ref();
        change.is_some_and(|c| c.transaction == transaction)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Member {
    pub name: Option<String>,
    pub membership: String,
}

#[derive(Debug, Default)]
pub struct Room {
    pub invited: bool,
    name: Option<String>,
    alias: Option<String>,
    pub heroes: Vec<String>,
    members: BTreeMap<String, Member>,
    /// `members` has everybody. The sync only mentions those who write.
    pub members_complete: bool,
    /// Content of `m.room.encryption`. Never goes away again.
    pub encryption: Option<Value>,
    pub history_visibility: Option<String>,
    pub unread: u64,
    pub highlights: u64,
    messages: Vec<Message>,
    /// Where older messages start; `None` at the beginning of the room.
    pub older: Option<String>,
    /// Edits whose message is not loaded: message, sender, new content.
    edits: HashMap<String, (String, Body)>,
    /// Who created the room. In newer rooms they may do everything.
    pub creators: Vec<String>,
    /// The devices in the call, by state key. Read by the crate `p4m-rtc`.
    call: BTreeMap<String, Event>,
}

impl Room {
    /// The events of the devices that are in the call or were when they vanished.
    pub fn call_members(&self) -> impl Iterator<Item = &Event> {
        self.call.values()
    }

    /// Whether a user is in the room. Only sure with `members_complete`.
    pub fn has_joined(&self, user: &str) -> bool {
        self.members
            .get(user)
            .is_some_and(|m| m.membership == "join")
    }

    /// Newest last.
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// The room's own name, or else the names of the people in it.
    pub fn display_name(&self, own_user: &str) -> Option<String> {
        if let Some(name) = self.name.as_ref().or(self.alias.as_ref()) {
            return Some(name.clone());
        }
        let names: Vec<&str> = if self.heroes.is_empty() {
            let present = self.members.iter().filter(|(user, member)| {
                *user != own_user && matches!(&*member.membership, "join" | "invite")
            });
            present
                .take(5)
                .map(|(user, _)| self.member_name(user))
                .collect()
        } else {
            self.heroes
                .iter()
                .map(|user| self.member_name(user))
                .collect()
        };
        (!names.is_empty()).then(|| names.join(", "))
    }

    /// Whether the name and membership of a user are known.
    pub fn knows_member(&self, user: &str) -> bool {
        self.members.contains_key(user)
    }

    /// Display name, or the user ID.
    pub fn member_name<'a>(&'a self, user: &'a str) -> &'a str {
        let member = self.members.get(user);
        member.and_then(|m| m.name.as_deref()).unwrap_or(user)
    }

    /// Who gets the keys of our messages.
    pub fn recipients(&self) -> impl Iterator<Item = &String> {
        // Invited people may read from their invitation on, unless the room says
        // that only members may.
        let invited = self.history_visibility.as_deref() != Some("joined");
        self.members
            .iter()
            .filter(move |(_, m)| m.membership == "join" || invited && m.membership == "invite")
            .map(|(user, _)| user)
    }

    /// State from the sync, an invitation or the member list.
    pub fn set_state(&mut self, event: &Event) {
        let text = |field: &str| {
            let value = event.content.get(field).and_then(Value::as_str);
            value.filter(|v| !v.trim().is_empty()).map(String::from)
        };
        match &*event.kind {
            "m.room.name" => self.name = text("name"),
            "m.room.canonical_alias" => self.alias = text("alias"),
            "m.room.history_visibility" => self.history_visibility = text("history_visibility"),
            "m.room.encryption" if event.content.get("algorithm").is_some() => {
                self.encryption = Some(event.content.clone());
            }
            "m.room.member" => {
                let Some(user) = event.state_key.clone() else {
                    return;
                };
                let member = Member {
                    name: text("displayname"),
                    membership: text("membership").unwrap_or_default(),
                };
                self.members.insert(user, member);
            }
            "m.room.create" => {
                let more = event.content.get("additional_creators");
                let more = more.and_then(Value::as_array).into_iter().flatten();
                let more = more.filter_map(Value::as_str).map(String::from);
                self.creators = std::iter::once(event.sender.clone()).chain(more).collect();
            }
            CALL_MEMBER => {
                let Some(key) = event.state_key.clone() else {
                    return;
                };
                // Somebody who left has an empty event.
                if event.content.as_object().is_none_or(|c| c.is_empty()) {
                    self.call.remove(&key);
                } else {
                    self.call.insert(key, event.clone());
                }
            }
            _ => {}
        }
    }

    /// The server left out messages: what we have no longer connects to the new
    /// ones. Messages on their way out stay.
    pub fn start_over(&mut self) {
        self.messages.retain(|m| m.state != SendState::Sent);
        self.edits.clear();
    }

    /// An event at the end of the timeline. Returns whether it is one more message.
    pub fn add_new(&mut self, event: &Event) -> bool {
        let mut is_new = false;
        if event.state_key.is_some() {
            self.set_state(event);
        } else if let Some(message) = self.read(event) {
            is_new = self.append(message);
        }
        if self.messages.len() > MAX_MESSAGES {
            let extra = self.messages.len() - MAX_MESSAGES;
            self.messages.drain(..extra);
        }
        is_new
    }

    /// An event before everything that is loaded.
    pub fn add_older(&mut self, event: &Event) {
        if event.state_key.is_none()
            && !self.messages.iter().any(|m| m.id == event.event_id)
            && let Some(message) = self.read(event)
        {
            // After a restart we may not know yet that it had arrived.
            if message.transaction.is_some() {
                let unsent = |m: &Message| m.state != SendState::Sent;
                self.messages
                    .retain(|m| !unsent(m) || m.transaction != message.transaction);
            }
            self.messages.insert(0, message);
        }
    }

    /// The message of an event. Edits and redactions change others instead.
    fn read(&mut self, event: &Event) -> Option<Message> {
        match &*event.kind {
            "m.room.redaction" => {
                let target = event.content.get("redacts").and_then(Value::as_str);
                let target = target.or(event.redacts.as_deref())?;
                self.messages.retain(|m| m.id.is_empty() || m.id != target);
                return None;
            }
            // Without its content, a deleted encrypted one looks as if the key was missing.
            _ if event.unsigned.redacted_because.is_some() => return None,
            "m.room.message" | "m.room.encrypted" => {}
            _ => return None,
        }
        if let Some((target, content)) = edit_of(event) {
            let body = read_body(content)?;
            let message = self.messages.iter_mut().find(|m| m.id == target);
            match message {
                // Only the author may edit.
                Some(message) if message.sender == event.sender => {
                    message.body = body;
                    message.edited = true;
                    // The sync can be faster than the answer.
                    let transaction = event.unsigned.transaction_id.as_deref();
                    if transaction.is_some_and(|t| message.has_change(t)) {
                        message.change = None;
                    }
                }
                Some(_) => {}
                None => {
                    // Going backwards, the newest edit comes first and counts.
                    let edit = (event.sender.clone(), body);
                    self.edits.entry(target.into()).or_insert(edit);
                }
            }
            return None;
        }
        let body = match &*event.kind {
            "m.room.encrypted" => Body::Undecryptable,
            _ => read_body(&event.content)?,
        };
        let mut message = Message {
            id: event.event_id.clone(),
            transaction: event.unsigned.transaction_id.clone(),
            sender: event.sender.clone(),
            time: event.origin_server_ts,
            body,
            edited: false,
            state: SendState::Sent,
            encrypted: None,
            change: None,
        };
        if let Some((sender, body)) = self.edits.remove(&message.id)
            && sender == message.sender
        {
            message.body = body;
            message.edited = true;
        }
        Some(message)
    }

    /// Returns whether it was not there yet.
    fn append(&mut self, message: Message) -> bool {
        let known = self.messages.iter_mut().find(|m| {
            m.id == message.id || m.transaction.is_some() && m.transaction == message.transaction
        });
        match known {
            Some(known) => {
                let change = known.change.take();
                *known = Message { change, ..message };
                false
            }
            None => {
                // What is still being sent stays at the end.
                let sent = self
                    .messages
                    .iter()
                    .rposition(|m| m.state == SendState::Sent);
                self.messages.insert(sent.map_or(0, |i| i + 1), message);
                true
            }
        }
    }

    /// Keep the original of a message that could not be decrypted.
    pub fn keep_encrypted(&mut self, event_id: &str, original: String) {
        if let Some(message) = self.messages.iter_mut().find(|m| m.id == event_id) {
            message.encrypted = Some(original);
        }
    }

    /// Messages that wait for a key: event ID and original.
    pub fn undecrypted(&self) -> Vec<(String, String)> {
        let waiting = self
            .messages
            .iter()
            .filter_map(|m| Some((m, m.encrypted.as_ref()?)));
        waiting
            .map(|(m, original)| (m.id.clone(), original.clone()))
            .collect()
    }

    /// The key arrived.
    pub fn decrypted(&mut self, event_id: &str, event: &Event) {
        let Some(at) = self.messages.iter().position(|m| m.id == event_id) else {
            return;
        };
        match self.read(event) {
            Some(message) => {
                let change = self.messages[at].change.take();
                self.messages[at] = Message { change, ..message };
            }
            // It was an edit or a reaction.
            None => self.messages.retain(|m| m.id != event_id),
        }
    }

    /// Show our own message before the server has it.
    pub fn sending(&mut self, transaction: &str, sender: &str, time: u64, text: &str) {
        self.messages.push(Message {
            id: String::new(),
            transaction: Some(transaction.into()),
            sender: sender.into(),
            time,
            body: Body::Text(text.into()),
            edited: false,
            state: SendState::Sending,
            encrypted: None,
            change: None,
        });
    }

    /// The result of sending: the event ID, or `None` if it failed.
    pub fn sent(&mut self, transaction: &str, event_id: Option<&str>) {
        let ours = |m: &Message| m.transaction.as_deref() == Some(transaction);
        let Some(message) = self.messages.iter_mut().find(|m| ours(m)) else {
            return;
        };
        match event_id {
            // The sync can be faster than the answer, or the answer gets lost.
            _ if message.state == SendState::Sent => {}
            Some(id) => {
                message.id = id.into();
                message.state = SendState::Sent;
            }
            None => message.state = SendState::Failed,
        }
    }

    /// Send a failed message again: its text. The transaction stays the same, so
    /// that the server drops the second one if the first had arrived after all.
    pub fn retry(&mut self, transaction: &str) -> Option<String> {
        let message = self.messages.iter_mut().find(|m| {
            m.state == SendState::Failed && m.transaction.as_deref() == Some(transaction)
        })?;
        let Body::Text(text) = &message.body else {
            return None;
        };
        message.state = SendState::Sending;
        Some(text.clone())
    }

    /// The user does not want a failed message any more. False if there is none.
    pub fn drop_unsent(&mut self, transaction: &str) -> bool {
        let before = self.messages.len();
        self.messages.retain(|m| {
            m.state != SendState::Failed || m.transaction.as_deref() != Some(transaction)
        });
        self.messages.len() < before
    }

    /// A message that `user` can change now: their own, and nothing is on its way for it.
    fn changeable(&mut self, event_id: &str, user: &str) -> Option<&mut Message> {
        let mut messages = self.messages.iter_mut();
        messages.find(|m| {
            m.state == SendState::Sent && m.id == event_id && m.sender == user && m.change.is_none()
        })
    }

    /// Show a new text for a message of `user` before the server has it.
    pub fn edit(
        &mut self,
        event_id: &str,
        user: &str,
        transaction: &str,
        text: &str,
    ) -> Option<Edit> {
        let message = self.changeable(event_id, user)?;
        let body = match &message.body {
            Body::Text(_) => Body::Text(text.into()),
            Body::Emote(_) => Body::Emote(text.into()),
            _ => return None,
        };
        message.change = Some(Change {
            transaction: transaction.into(),
            body: Some(body.clone()),
            failed: false,
        });
        Some(Edit {
            event_id: event_id.into(),
            transaction: transaction.into(),
            body,
        })
    }

    /// Mark a message of `user` as about to be deleted. False if that is not possible.
    pub fn delete(&mut self, event_id: &str, user: &str, transaction: &str) -> bool {
        let Some(message) = self.changeable(event_id, user) else {
            return false;
        };
        message.change = Some(Change {
            transaction: transaction.into(),
            body: None,
            failed: false,
        });
        true
    }

    /// The result of an edit or a deletion. False if the sync has brought it already.
    pub fn changed(&mut self, event_id: &str, transaction: &str, worked: bool) -> bool {
        let Some(at) = self.messages.iter().position(|m| m.id == event_id) else {
            return true;
        };
        let message = &mut self.messages[at];
        if !message.has_change(transaction) {
            return false;
        }
        match message.change.take() {
            // The user can send the new text again.
            Some(change) if !worked && change.body.is_some() => {
                message.change = Some(Change {
                    failed: true,
                    ..change
                });
            }
            Some(Change {
                body: Some(body), ..
            }) if worked => {
                message.body = body;
                message.edited = true;
            }
            _ if worked => {
                self.messages.remove(at);
            }
            _ => {}
        }
        true
    }

    fn failed_edit(&mut self, transaction: &str) -> Option<&mut Message> {
        let mut messages = self.messages.iter_mut();
        messages.find(|m| m.has_change(transaction) && m.change.as_ref().is_some_and(|c| c.failed))
    }

    /// Send a new text again that failed, as the same transaction like in [`Self::retry`].
    pub fn retry_edit(&mut self, transaction: &str) -> Option<Edit> {
        let message = self.failed_edit(transaction)?;
        let change = message.change.as_mut()?;
        change.failed = false;
        Some(Edit {
            event_id: message.id.clone(),
            transaction: transaction.into(),
            body: change.body.clone()?,
        })
    }

    /// Back to the old text after an edit failed. False if there is none.
    pub fn drop_edit(&mut self, transaction: &str) -> bool {
        let message = self.failed_edit(transaction);
        message.is_some_and(|m| m.change.take().is_some())
    }
}

/// The message that an event replaces, and the new content.
fn edit_of(event: &Event) -> Option<(&str, &Value)> {
    let relation = event.content.get("m.relates_to")?;
    if relation.get("rel_type")?.as_str()? != "m.replace" {
        return None;
    }
    let target = relation.get("event_id")?.as_str()?;
    Some((target, event.content.get("m.new_content")?))
}

fn read_body(content: &Value) -> Option<Body> {
    let kind = content.get("msgtype")?.as_str()?;
    let text = content.get("body")?.as_str()?.to_string();
    Some(match kind {
        "m.text" => Body::Text(without_quote(content, text)),
        "m.emote" => Body::Emote(text),
        "m.notice" => Body::Notice(text),
        _ => match read_image(content, &text).filter(|_| kind == "m.image") {
            Some(image) => Body::Image(image.into()),
            None => Body::Attachment {
                kind: kind.into(),
                name: text,
            },
        },
    })
}

fn read_image(content: &Value, text: &str) -> Option<Image> {
    let info = content.get("info");
    // Encrypted ones have an object with the key instead of the address.
    let file = |of: Option<&Value>, plain: &str, encrypted: &str, size: Option<&Value>| {
        let secret = of?.get(encrypted).filter(|f| f.is_object());
        let url = secret.map_or(of?.get(plain), |f| f.get("url"))?.as_str()?;
        Some(File {
            url: url.into(),
            secret: secret.cloned(),
            size: size.and_then(Value::as_u64),
        })
    };
    let number = |of: Option<&Value>, name: &str| of?.get(name)?.as_u64();
    let side = |name| u32::try_from(number(info, name)?).ok().filter(|n| *n > 0);
    let thumbnail_info = info.and_then(|i| i.get("thumbnail_info"));
    let name = content.get("filename").and_then(Value::as_str);
    Some(Image {
        name: name.unwrap_or(text).into(),
        // Without a file name the text is one.
        caption: name.filter(|n| *n != text).map(|_| text.into()),
        size: side("w").zip(side("h")),
        file: file(
            Some(content),
            "url",
            "file",
            info.and_then(|i| i.get("size")),
        )?,
        thumbnail: file(
            info,
            "thumbnail_url",
            "thumbnail_file",
            thumbnail_info.and_then(|i| i.get("size")),
        ),
    })
}

/// Older clients put the message they reply to in front, as lines with "> ".
fn without_quote(content: &Value, text: String) -> String {
    let is_reply = content.pointer("/m.relates_to/m.in_reply_to").is_some();
    if !is_reply || !text.starts_with("> ") {
        return text;
    }
    let lines = text.lines().skip_while(|line| line.starts_with('>'));
    let rest: Vec<&str> = lines.collect();
    let rest = rest.join("\n").trim_start().to_string();
    if rest.is_empty() { text } else { rest }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(value: Value) -> Event {
        serde_json::from_value(value).unwrap()
    }

    fn image(content: Value) -> Body {
        let mut content = content;
        content["msgtype"] = "m.image".into();
        read_body(&content).unwrap()
    }

    #[test]
    fn pictures_with_and_without_encryption() {
        let Body::Image(plain) = image(json!({
            "body": "cat.jpg", "url": "mxc://a/1",
            "info": {"w": 4000, "h": 3000, "size": 12345, "thumbnail_url": "mxc://a/2"},
        })) else {
            panic!("no image");
        };
        assert_eq!((&*plain.name, &plain.caption), ("cat.jpg", &None));
        assert_eq!(plain.size, Some((4000, 3000)));
        assert_eq!(
            (&*plain.file.url, plain.file.size),
            ("mxc://a/1", Some(12345))
        );
        assert_eq!(plain.thumbnail.unwrap().url, "mxc://a/2");

        let Body::Image(encrypted) = image(json!({
            "body": "Our cat", "filename": "cat.jpg",
            "file": {"url": "mxc://a/3", "key": {"k": "SECRET"}},
        })) else {
            panic!("no image");
        };
        assert_eq!(encrypted.caption.as_deref(), Some("Our cat"));
        assert!(encrypted.file.secret.is_some() && encrypted.thumbnail.is_none());
        assert!(!format!("{encrypted:?}").contains("SECRET"));
    }

    #[test]
    fn nonsense_in_pictures_does_not_matter() {
        // Nothing to load: only its name.
        assert!(matches!(
            image(json!({"body": "x"})),
            Body::Attachment { .. }
        ));
        assert!(matches!(
            image(json!({"body": "x", "file": {}})),
            Body::Attachment { .. }
        ));
        for info in [
            json!([]),
            json!({"w": -1, "h": 1e300}),
            json!({"w": 0, "h": 9, "size": "x"}),
        ] {
            let Body::Image(image) = image(json!({"body": "x", "url": "mxc://a/1", "info": info}))
            else {
                panic!("no image");
            };
            assert_eq!((image.size, image.file.size), (None, None));
        }
    }

    #[test]
    fn devices_join_and_leave_the_call() {
        let member = |content: Value| {
            event(json!({
                "type": CALL_MEMBER, "state_key": "_@a:b_DEV_m.call", "sender": "@a:b",
                "event_id": "$1", "content": content,
            }))
        };
        let mut room = Room::default();
        room.add_new(&member(json!({"device_id": "DEV"})));
        let device = |room: &Room| {
            let mut members = room.call_members();
            members.next().map(|e| e.content["device_id"].clone())
        };
        assert_eq!(device(&room), Some(json!("DEV")));
        room.add_new(&member(json!({})));
        assert_eq!(device(&room), None);
    }

    fn text(id: &str, sender: &str, body: &str) -> Event {
        event(json!({
            "type": "m.room.message", "event_id": id, "sender": sender,
            "origin_server_ts": 1, "content": {"msgtype": "m.text", "body": body},
        }))
    }

    fn edit(id: &str, sender: &str, target: &str, body: &str) -> Event {
        event(json!({
            "type": "m.room.message", "event_id": id, "sender": sender,
            "content": {
                "msgtype": "m.text", "body": format!("* {body}"),
                "m.new_content": {"msgtype": "m.text", "body": body},
                "m.relates_to": {"rel_type": "m.replace", "event_id": target},
            },
        }))
    }

    fn member(user: &str, membership: &str, name: Option<&str>) -> Event {
        event(json!({
            "type": "m.room.member", "state_key": user, "sender": user,
            "content": {"membership": membership, "displayname": name},
        }))
    }

    fn bodies(room: &Room) -> Vec<String> {
        let texts = room.messages().iter().map(|m| match &m.body {
            Body::Text(text) => text.clone(),
            other => format!("{other:?}"),
        });
        texts.collect()
    }

    #[test]
    fn a_room_without_a_name_is_called_after_its_people() {
        let mut room = Room::default();
        assert_eq!(room.display_name("@me:x"), None);
        room.set_state(&member("@me:x", "join", Some("Me")));
        room.set_state(&member("@anna:x", "join", Some("Anna")));
        room.set_state(&member("@ben:x", "invite", None));
        room.set_state(&member("@gone:x", "leave", Some("Gone")));
        assert_eq!(room.display_name("@me:x").unwrap(), "Anna, @ben:x");
        room.set_state(&event(json!({
            "type": "m.room.name", "state_key": "", "content": {"name": "Team"},
        })));
        assert_eq!(room.display_name("@me:x").unwrap(), "Team");
    }

    #[test]
    fn keys_go_to_members_and_invited_people() {
        let mut room = Room::default();
        for (user, membership) in [("@a:x", "join"), ("@b:x", "invite"), ("@c:x", "ban")] {
            room.set_state(&member(user, membership, None));
        }
        assert_eq!(room.recipients().collect::<Vec<_>>(), ["@a:x", "@b:x"]);
        room.history_visibility = Some("joined".into());
        assert_eq!(room.recipients().collect::<Vec<_>>(), ["@a:x"]);
    }

    #[test]
    fn encryption_cannot_be_switched_off() {
        let mut room = Room::default();
        let state = |content| {
            event(json!({
                "type": "m.room.encryption", "state_key": "", "content": content,
            }))
        };
        room.set_state(&state(json!({"algorithm": "m.megolm.v1.aes-sha2"})));
        room.set_state(&state(json!({})));
        assert!(room.encryption.is_some());
    }

    #[test]
    fn only_the_author_can_edit() {
        let mut room = Room::default();
        room.add_new(&text("$1", "@a:x", "helo"));
        room.add_new(&edit("$2", "@b:x", "$1", "hacked"));
        assert_eq!(bodies(&room), ["helo"]);
        room.add_new(&edit("$3", "@a:x", "$1", "hello"));
        assert_eq!(bodies(&room), ["hello"]);
        assert!(room.messages()[0].edited);
    }

    #[test]
    fn an_edit_finds_its_message_when_that_is_loaded_later() {
        let mut room = Room::default();
        room.add_new(&edit("$9", "@a:x", "$1", "second version"));
        room.add_older(&edit("$8", "@a:x", "$1", "first version"));
        room.add_older(&text("$1", "@a:x", "original"));
        assert_eq!(bodies(&room), ["second version"]);
    }

    #[test]
    fn redacted_messages_disappear() {
        let mut room = Room::default();
        room.add_new(&text("$1", "@a:x", "one"));
        room.add_new(&text("$2", "@a:x", "two"));
        // Old and new form of the event.
        room.add_new(&event(json!({"type": "m.room.redaction", "redacts": "$1"})));
        assert_eq!(bodies(&room), ["two"]);
        room.add_new(&event(
            json!({"type": "m.room.redaction", "content": {"redacts": "$2"}}),
        ));
        assert!(room.messages().is_empty());
    }

    #[test]
    fn deleted_messages_do_not_come_back_as_empty_shells() {
        // What the server keeps of them, for example after a restart.
        let shell = |id: &str, kind: &str| {
            event(json!({
                "type": kind, "event_id": id, "sender": "@a:x", "content": {},
                "unsigned": {"redacted_because": {"type": "m.room.redaction", "redacts": id}},
            }))
        };
        let mut room = Room::default();
        assert!(!room.add_new(&shell("$1", "m.room.message")));
        assert!(!room.add_new(&shell("$2", "m.room.encrypted")));
        room.add_older(&shell("$3", "m.room.encrypted"));
        assert!(room.messages().is_empty());
    }

    /// An event of ours, as the sync brings it.
    fn echo(mut event: Event, transaction: &str) -> Event {
        event.unsigned.transaction_id = Some(transaction.into());
        event
    }

    #[test]
    fn only_our_own_sent_texts_can_be_edited() {
        let mut room = Room::default();
        room.add_new(&text("$1", "@a:x", "not ours"));
        room.add_new(&event(json!({
            "type": "m.room.message", "event_id": "$2", "sender": "@me:x",
            "content": {"msgtype": "m.file", "body": "x.pdf"},
        })));
        room.sending("t1", "@me:x", 5, "on its way");
        for id in ["$1", "$2", "", "$unknown"] {
            assert_eq!(room.edit(id, "@me:x", "t2", "new"), None, "{id:?}");
        }
        assert_eq!(bodies(&room)[0], "not ours");
        // The file can go, but not the message of somebody else.
        assert!(!room.delete("$1", "@me:x", "t3") && !room.delete("", "@me:x", "t3"));
        assert!(room.delete("$2", "@me:x", "t3"));
    }

    #[test]
    fn an_edit_of_ours_is_shown_at_once_and_counts_once() {
        for sync_first in [false, true] {
            let mut room = Room::default();
            room.add_new(&text("$1", "@me:x", "helo"));
            let edited = room.edit("$1", "@me:x", "t1", "hello").unwrap();
            assert_eq!(edited.body, Body::Text("hello".into()));
            let message = &room.messages()[0];
            assert_eq!(message.shown(), &edited.body);
            assert_eq!((message.text(), message.edited), (Some("helo"), false));
            // One after the other.
            assert_eq!(room.edit("$1", "@me:x", "t2", "again"), None);
            assert!(!room.delete("$1", "@me:x", "t2"));

            let synced = echo(edit("$2", "@me:x", "$1", "hello"), "t1");
            if sync_first {
                room.add_new(&synced);
                // The answer was lost, but it is there.
                assert!(!room.changed("$1", "t1", false));
            } else {
                assert!(room.changed("$1", "t1", true));
                room.add_new(&synced);
            }
            let message = &room.messages()[0];
            assert_eq!(
                (bodies(&room), message.edited),
                (vec!["hello".into()], true)
            );
            assert_eq!(message.change, None);
        }
    }

    #[test]
    fn a_failed_edit_can_be_sent_again_or_dropped() {
        let mut room = Room::default();
        let emote = json!({
            "type": "m.room.message", "event_id": "$1", "sender": "@me:x",
            "content": {"msgtype": "m.emote", "body": "waves"},
        });
        room.add_new(&event(emote));
        let first = room.edit("$1", "@me:x", "t1", "jumps").unwrap();
        // Not while it is on its way.
        assert_eq!(room.retry_edit("t1"), None);
        assert!(!room.drop_edit("t1"));
        assert!(room.changed("$1", "t1", false));
        assert_eq!(room.messages()[0].shown(), &Body::Emote("jumps".into()));
        assert!(room.messages()[0].change.as_ref().unwrap().failed);
        assert_eq!(room.retry_edit("t1"), Some(first));
        // Somebody else of us was faster; ours comes later and counts in the end.
        room.changed("$1", "t1", false);
        room.add_new(&edit("$2", "@me:x", "$1", "from the phone"));
        assert_eq!(room.messages()[0].shown(), &Body::Emote("jumps".into()));
        assert!(room.drop_edit("t1"));
        assert_eq!(bodies(&room), ["from the phone"]);
        assert!(!room.drop_edit("t1"));
    }

    #[test]
    fn a_deleted_message_goes_away_and_stays_if_that_failed() {
        let mut room = Room::default();
        for id in ["$1", "$2", "$3"] {
            room.add_new(&text(id, "@me:x", id));
        }
        for id in ["$1", "$2"] {
            assert!(room.delete(id, "@me:x", &format!("t{id}")));
        }
        assert_eq!(bodies(&room), ["$1", "$2", "$3"]);
        // The late echo of the message itself changes nothing.
        room.add_new(&text("$1", "@me:x", "$1"));
        assert!(room.changed("$1", "t$1", true));
        assert!(room.changed("$2", "t$2", false));
        assert_eq!(bodies(&room), ["$2", "$3"]);
        assert_eq!(room.messages()[0].change, None);
        // The sync first, then the answer.
        assert!(room.delete("$2", "@me:x", "t4"));
        room.add_new(&event(json!({"type": "m.room.redaction", "redacts": "$2"})));
        room.changed("$2", "t4", true);
        assert_eq!(bodies(&room), ["$3"]);
    }

    #[test]
    fn the_event_of_an_edit() {
        let mut room = Room::default();
        room.add_new(&text("$1", "@me:x", "helo"));
        let edit = room.edit("$1", "@me:x", "t1", "hello\nyou").unwrap();
        let sent = event(json!({
            "type": "m.room.message", "event_id": "$2", "sender": "@me:x",
            "content": edit.content().unwrap(),
        }));
        assert_eq!(sent.content["body"], "* hello\nyou");
        let mut other = Room::default();
        other.add_new(&text("$1", "@me:x", "helo"));
        other.add_new(&sent);
        assert_eq!(bodies(&other), ["hello\nyou"]);
    }

    #[test]
    fn our_own_message_appears_once() {
        let echo = |id: &str| {
            let mut event = text(id, "@me:x", "hi");
            event.unsigned.transaction_id = Some("t1".into());
            event
        };
        // The answer first, then the sync; and the other way round.
        for sync_first in [false, true] {
            let mut room = Room::default();
            room.sending("t1", "@me:x", 5, "hi");
            assert_eq!(room.messages()[0].state, SendState::Sending);
            if sync_first {
                room.add_new(&echo("$1"));
                room.sent("t1", Some("$1"));
                room.sent("t1", None);
            } else {
                room.sent("t1", Some("$1"));
                room.add_new(&echo("$1"));
            }
            assert_eq!(bodies(&room), ["hi"]);
            assert_eq!(room.messages()[0].id, "$1");
            assert_eq!(room.messages()[0].state, SendState::Sent);
        }
    }

    #[test]
    fn unsent_messages_stay_at_the_end_and_survive_a_gap() {
        let mut room = Room::default();
        room.add_new(&text("$1", "@a:x", "one"));
        room.sending("t1", "@me:x", 5, "mine");
        room.add_new(&text("$2", "@a:x", "two"));
        assert_eq!(bodies(&room), ["one", "two", "mine"]);
        room.sent("t1", None);
        room.start_over();
        assert_eq!(bodies(&room), ["mine"]);
        assert_eq!(room.retry("t1").as_deref(), Some("mine"));
        assert_eq!(room.messages()[0].state, SendState::Sending);
        // It is on its way: a second tap does not send it twice, and it stays.
        assert_eq!(room.retry("t1"), None);
        assert!(!room.drop_unsent("t1"));
        room.sent("t1", None);
        assert!(room.drop_unsent("t1"));
        assert!(room.messages().is_empty());
    }

    #[test]
    fn an_unsent_message_that_had_arrived_is_not_shown_twice() {
        let mut room = Room::default();
        for transaction in ["t1", "t2"] {
            room.sending(transaction, "@me:x", 5, transaction);
            room.sent(transaction, None);
        }
        room.add_new(&text("$2", "@a:x", "newer"));
        let mut arrived = text("$1", "@me:x", "t1");
        arrived.unsigned.transaction_id = Some("t1".into());
        room.add_older(&arrived);
        assert_eq!(bodies(&room), ["t1", "newer", "t2"]);
        assert_eq!(room.messages()[0].state, SendState::Sent);
    }

    #[test]
    fn only_more_messages_are_new() {
        let mut room = Room::default();
        assert!(room.add_new(&text("$1", "@a:x", "one")));
        assert!(!room.add_new(&text("$1", "@a:x", "one")));
        assert!(!room.add_new(&edit("$2", "@a:x", "$1", "two")));
        assert!(!room.add_new(&member("@b:x", "join", None)));
        let reaction = json!({"type": "m.reaction", "event_id": "$3", "sender": "@b:x"});
        assert!(!room.add_new(&event(reaction)));
        // Whatever it is, somebody wrote something.
        let encrypted = json!({"type": "m.room.encrypted", "event_id": "$4", "sender": "@b:x"});
        assert!(room.add_new(&event(encrypted)));
    }

    #[test]
    fn a_late_key_makes_the_message_readable_in_its_place() {
        let mut room = Room::default();
        let encrypted = event(json!({
            "type": "m.room.encrypted", "event_id": "$1", "sender": "@a:x",
            "content": {"ciphertext": "xyz"},
        }));
        room.add_new(&encrypted);
        room.keep_encrypted("$1", "original".into());
        room.add_new(&text("$2", "@a:x", "after"));
        assert_eq!(bodies(&room), ["Undecryptable", "after"]);
        assert_eq!(
            room.undecrypted(),
            [("$1".to_string(), "original".to_string())]
        );
        room.decrypted("$1", &text("$1", "@a:x", "secret"));
        assert_eq!(bodies(&room), ["secret", "after"]);
        assert!(room.undecrypted().is_empty());
    }

    #[test]
    fn replies_lose_the_quote() {
        let mut room = Room::default();
        let mut reply = text("$1", "@a:x", "> <@b:x> question\n> more\n\nanswer\n> kept");
        reply.content["m.relates_to"] = json!({"m.in_reply_to": {"event_id": "$0"}});
        room.add_new(&reply);
        room.add_new(&text("$2", "@a:x", "> no reply"));
        assert_eq!(bodies(&room), ["answer\n> kept", "> no reply"]);
    }

    #[test]
    fn strange_events_are_ignored() {
        let mut room = Room::default();
        for content in [json!({}), json!([1]), json!({"msgtype": 5}), json!("text")] {
            room.add_new(&event(
                json!({"type": "m.room.message", "content": content}),
            ));
            room.set_state(&event(json!({"type": "m.room.member", "content": content})));
        }
        assert!(room.messages().is_empty() && room.members.is_empty());
    }
}
