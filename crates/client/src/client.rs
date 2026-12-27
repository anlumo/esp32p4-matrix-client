//! The Matrix client: login, sync, sending. All calls block, so the firmware runs
//! the sync and the sending in tasks of their own.

use std::collections::{BTreeMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use log::{info, warn};
use matrix_sdk_crypto::olm::EncryptionSettings;
use matrix_sdk_crypto::types::events::room::encrypted::EncryptedEvent;
use matrix_sdk_crypto::types::requests::{AnyOutgoingRequest, OutgoingRequest};
use matrix_sdk_crypto::{
    CollectStrategy, DecryptionSettings, EncryptionSyncChanges, OlmMachine, OlmMachineBuilder,
    TrustRequirement,
};
use p4m_core::kv::{Batch, Kv};
use p4m_core::lock::LongLock;
use ruma::api::client::config::set_global_account_data;
use ruma::api::client::filter::{FilterDefinition, LazyLoadOptions};
use ruma::api::client::keys::get_keys;
use ruma::api::client::membership::{get_member_events, join_room_by_id, leave_room};
use ruma::api::client::message::{get_message_events, send_message_event};
use ruma::api::client::profile::get_profile;
use ruma::api::client::read_marker::set_read_marker;
use ruma::api::client::redact::redact_event;
use ruma::api::client::relations::get_relating_events_with_rel_type;
use ruma::api::client::room::create_room;
use ruma::api::client::session::{get_login_types, login, logout};
use ruma::api::client::sync::sync_events::v3 as sync_events;
use ruma::api::client::to_device::send_event_to_device;
use ruma::api::client::uiaa::{MatrixUserIdentifier, UserIdentifier};
use ruma::api::client::user_directory::search_users;
use ruma::events::relation::RelationType;
use ruma::events::room::encryption::RoomEncryptionEventContent;
use ruma::events::room::history_visibility::HistoryVisibility;
use ruma::events::sticky::StickyDurationMs;
use ruma::events::{AnyMessageLikeEventContent, GlobalAccountDataEventType};
use ruma::serde::Raw;
use ruma::{
    EventId, MilliSecondsSinceUnixEpoch, OwnedDeviceId, OwnedEventId, OwnedRoomId, OwnedUserId,
    RoomId, TransactionId, UInt, UserId,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_json::value::to_raw_value;

use crate::api::{Api, Error, Http, Result, TIMEOUT};
use crate::room::{CALL_MEMBER, Edit, Event, Message, Room};
use crate::signal::Signals;
use crate::store::FlashCryptoStore;
use crate::trust::TrustState;

const SESSION: &str = "login";
/// Messages that the server may not have yet, by room and transaction ID.
const OUTBOX: &str = "outbox";
/// Messages per room in a sync, and per page of older ones.
const PAGE: u32 = 20;
/// The first sync has every room: only enough for the list. Opening a room loads
/// more.
const FIRST_PAGE: u32 = 4;
/// The state we use. Large rooms have thousands of other state events.
const STATE_TYPES: [&str; 7] = [
    "m.room.name",
    "m.room.canonical_alias",
    "m.room.encryption",
    "m.room.history_visibility",
    "m.room.member",
    "m.room.create",
    CALL_MEMBER,
];
const MEGOLM: &str = "m.megolm.v1.aes-sha2";
/// For what is left of a deleted message. Synapse allows one event in 5 s after the first
/// ten.
const REDACT_TRIES: u32 = 5;
const REDACT_PAUSE: Duration = Duration::from_secs(10);
/// We show messages from devices that nobody has verified, as other clients do.
const DECRYPTION: DecryptionSettings = DecryptionSettings {
    sender_device_trust_requirement: TrustRequirement::Untrusted,
};

/// Contains the access token, so there is no `Debug`.
#[derive(Clone, Serialize, Deserialize)]
struct Session {
    base_url: String,
    user: OwnedUserId,
    device: OwnedDeviceId,
    token: String,
}

#[derive(Serialize, Deserialize)]
struct Unsent {
    time: u64,
    text: String,
}

/// Start of the keys of all unsent messages of a room.
fn outbox(room: &RoomId) -> String {
    format!("{OUTBOX}\0{room}\0")
}

/// A line of the room list.
#[derive(Debug, Clone)]
pub struct RoomInfo {
    pub id: OwnedRoomId,
    /// `None` for a room without a name and other people.
    pub name: Option<String>,
    pub invited: bool,
    pub encrypted: bool,
    pub unread: u64,
    pub highlights: u64,
    pub last: Option<Message>,
}

pub struct Client {
    pub(crate) api: Api,
    pub(crate) kv: Arc<Kv>,
    pub(crate) store: FlashCryptoStore,
    pub(crate) user: OwnedUserId,
    pub(crate) device: OwnedDeviceId,
    pub(crate) machine: OlmMachine,
    /// The SDK's encryption is async, but never waits for the network.
    pub(crate) runtime: tokio::runtime::Runtime,
    pub(crate) rooms: Mutex<BTreeMap<OwnedRoomId, Room>>,
    since: Mutex<Option<String>>,
    /// Random, but the same if the first sync has to be tried again: then the
    /// repeated answer is welcome.
    first_timeout: Duration,
    /// One at a time: requests of the encryption, and encrypted messages.
    outgoing: LongLock<()>,
    pub(crate) sending: LongLock<()>,
    /// Set at the logout. Held while a sync is taken in.
    closed: LongLock<bool>,
    /// The same for a text that is stored, which must not wait for a sync.
    forgotten: AtomicBool,
    pub(crate) trust: TrustState,
    pub(crate) signals: Signals,
    /// See [`Self::take_news`].
    news: AtomicBool,
}

pub(crate) fn internal(e: impl std::fmt::Display) -> Error {
    Error::Internal(e.to_string())
}

fn parse(json: &str) -> Option<Event> {
    let event = serde_json::from_str(json);
    event.inspect_err(|e| warn!("unreadable event: {e}")).ok()
}

impl Client {
    /// Log in with a password and start with an empty store.
    ///
    /// `server` is what the user typed, see [`Api::discover`]; `user` is a name or a
    /// whole user ID.
    pub fn login(
        http: Arc<dyn Http>,
        kv: Arc<Kv>,
        server: &str,
        user: &str,
        password: &str,
        device_name: &str,
    ) -> Result<Self> {
        let api = Api::discover(http, server)?;
        let flows = api.call(get_login_types::v3::Request::new())?.flows;
        let with_password = |flow: &_| matches!(flow, get_login_types::v3::LoginType::Password(_));
        if !flows.iter().any(with_password) {
            return Err(Error::NoPasswordLogin);
        }
        let user = UserIdentifier::Matrix(MatrixUserIdentifier::new(user.trim().into()));
        let password = login::v3::Password::new(user, password.into());
        let mut request = login::v3::Request::new(login::v3::LoginInfo::Password(password));
        request.initial_device_display_name = Some(device_name.into());
        let response = api.call(request)?;

        // Keys of an earlier login are useless to this device.
        if kv.used() > 0 {
            kv.wipe().map_err(internal)?;
        }
        let session = Session {
            base_url: api.base_url().into(),
            user: response.user_id,
            device: response.device_id,
            token: response.access_token,
        };
        let mut batch = Batch::default();
        batch.put(SESSION, serde_json::to_vec(&session).map_err(internal)?);
        kv.write(batch).map_err(internal)?;
        Self::start(api, kv, session)
    }

    /// Whether there is a stored login.
    pub fn has_session(kv: &Kv) -> bool {
        kv.get(SESSION).is_some()
    }

    /// Carry on with the stored login, if there is one.
    pub fn restore(http: Arc<dyn Http>, kv: Arc<Kv>) -> Result<Option<Self>> {
        let Some(session) = kv.get(SESSION) else {
            return Ok(None);
        };
        let session: Session = serde_json::from_slice(&session).map_err(internal)?;
        let api = Api::connect(http, &session.base_url)?;
        Self::start(api, kv, session).map(Some)
    }

    fn start(api: Api, kv: Arc<Kv>, session: Session) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(internal)?;
        let store = FlashCryptoStore::new(kv.clone());
        let machine = OlmMachineBuilder::new(&session.user, &session.device)
            .with_crypto_store(store.clone())
            .build();
        let machine = runtime.block_on(machine).map_err(internal)?;
        // The first sync after a start does not say whose devices changed.
        runtime
            .block_on(machine.mark_all_tracked_users_as_dirty())
            .map_err(internal)?;
        info!("logged in as {}, device {}", session.user, session.device);
        Ok(Self {
            api: api.with_token(Some(session.token)),
            kv,
            store,
            user: session.user,
            device: session.device,
            machine,
            runtime,
            rooms: Default::default(),
            since: Default::default(),
            first_timeout: Duration::from_millis(RandomState::new().hash_one(0) % 30_000),
            outgoing: Default::default(),
            sending: Default::default(),
            closed: Default::default(),
            forgotten: Default::default(),
            trust: Default::default(),
            signals: Default::default(),
            news: Default::default(),
        })
    }

    /// Log out and erase the login and all keys, even if the server does not answer.
    pub fn logout(&self) -> Result<()> {
        if let Err(e) = self.api.call(logout::v3::Request::new()) {
            warn!("logout: {e}");
        }
        self.forget()
    }

    /// Erase the login and all keys. The client is of no use afterwards.
    pub fn forget(&self) -> Result<()> {
        // A sync in another task must not write its keys into the empty store.
        let mut closed = self.closed.lock();
        *closed = true;
        self.forgotten.store(true, Ordering::SeqCst);
        self.kv.wipe().map_err(internal)
    }

    pub fn user(&self) -> &UserId {
        &self.user
    }

    pub fn device(&self) -> &str {
        self.device.as_str()
    }

    /// For requests that have no function here.
    pub fn api(&self) -> &Api {
        &self.api
    }

    pub(crate) fn block<T, E: std::fmt::Display>(
        &self,
        future: impl Future<Output = std::result::Result<T, E>>,
    ) -> Result<T> {
        self.runtime.block_on(future).map_err(internal)
    }

    // --- Receiving ---

    /// Wait up to `timeout` for news and take them in. Returns the rooms that
    /// changed. The first call gets the current state and does not wait.
    pub fn sync(&self, timeout: Duration) -> Result<Vec<OwnedRoomId>> {
        let since = self.since.lock().unwrap().clone();
        let mut request = sync_events::Request::new();
        if since.is_some() {
            request.filter = Some(filter(PAGE).into());
            request.timeout = Some(timeout);
        } else {
            request.filter = Some(filter(FIRST_PAGE).into());
            // Has no effect here, except that Synapse does not take this for the
            // first request before a restart and repeat its old answer. The number
            // of one-time keys in there makes us upload more and more of them.
            request.timeout = Some(self.first_timeout);
        }
        request.since = since;
        // When two people change something at the same moment, a timeline does not say
        // what counts in the end. For example, both call each other.
        request.use_state_after = true;
        let response = self.api.call_with_timeout(request, timeout + TIMEOUT)?;
        let closed = self.closed.lock();
        if *closed {
            return Err(internal("logged out"));
        }

        // Keys first: the messages of the same answer need them. If this fails, the
        // same answer is fetched again.
        let changes = EncryptionSyncChanges {
            to_device_events: response.to_device.events,
            changed_devices: &response.device_lists,
            one_time_keys_counts: &response.device_one_time_keys_count,
            unused_fallback_keys: response.device_unused_fallback_key_types.as_deref(),
            next_batch_token: Some(response.next_batch.clone()),
        };
        let received = self.machine.receive_sync_changes(changes, &DECRYPTION);
        let (to_device, new_keys) = self.block(received)?;
        self.signals.keep_to_device(to_device);

        if !new_keys.is_empty() {
            self.trust.new_keys.store(true, Ordering::Relaxed);
        }

        let mut changed = HashSet::new();
        for (id, room) in response.rooms.join {
            self.take_in(&id, room);
            changed.insert(id);
        }
        let mut rooms = self.rooms.lock().unwrap();
        for (id, invitation) in response.rooms.invite {
            let room = rooms.entry(id.clone()).or_default();
            room.invited = true;
            let events = invitation.invite_state.events.iter();
            for event in events.filter_map(|e| parse(e.json().get())) {
                room.set_state(&event);
            }
            changed.insert(id);
        }
        for id in response.rooms.leave.into_keys() {
            rooms.remove(&id);
            let unsent = self.kv.scan(&outbox(&id)).into_iter();
            self.forget_unsent(unsent.map(|(key, _)| key));
            changed.insert(id);
        }
        drop(rooms);
        *self.since.lock().unwrap() = Some(response.next_batch);

        for id in new_keys.into_iter().map(|key| key.room_id) {
            if self.decrypt_waiting(&id) {
                changed.insert(id);
            }
        }
        // These come up again after the next sync.
        let steps = self
            .send_outgoing()
            .and_then(|_| self.advance_verification())
            .and_then(|_| self.take_backup_key());
        if let Err(e) = steps {
            warn!("requests of the encryption: {e}");
        }
        Ok(changed.into_iter().collect())
    }

    /// Whether somebody else has written since the last time, in a room that the user
    /// wants to hear of, and the user has not read it elsewhere. Not what was there at the
    /// start.
    pub fn take_news(&self) -> bool {
        self.news.swap(false, Ordering::Relaxed)
    }

    /// News of a joined room.
    fn take_in(&self, id: &RoomId, news: sync_events::JoinedRoom) {
        // Decrypting takes time, and the screens want to read the rooms.
        let timeline = news.timeline.events.iter();
        let timeline: Vec<_> = timeline
            .filter_map(|event| self.read_event(id, event.json().get()))
            .collect();
        let state = match &news.state {
            sync_events::State::Before(state) | sync_events::State::After(state) => {
                let events = state.events.iter();
                events.filter_map(|e| parse(e.json().get())).collect()
            }
            _ => Vec::new(),
        };

        // The server has these.
        let ours = timeline.iter();
        let ours = ours.filter_map(|(event, _)| event.unsigned.transaction_id.as_ref());
        self.forget_unsent(ours.map(|transaction| outbox(id) + transaction));

        let mut rooms = self.rooms.lock().unwrap();
        // Not the messages from before we joined.
        let mut is_news = rooms.get(id).is_some_and(|room| !room.invited);
        let known = rooms.contains_key(id);
        let room = rooms.entry(id.to_owned()).or_default();
        if !known {
            self.restore_unsent(id, room);
        }
        room.invited = false;
        if !news.summary.heroes.is_empty() {
            let heroes = news.summary.heroes.iter();
            room.heroes = heroes.map(|user| user.to_string()).collect();
        }
        let count = |n: Option<UInt>| n.map_or(0, u64::from);
        room.unread = count(news.unread_notifications.notification_count);
        room.highlights = count(news.unread_notifications.highlight_count);
        // Older servers send the state before the timeline.
        let is_final = matches!(news.state, sync_events::State::After(_));
        for event in &state {
            room.set_state(event);
        }
        if news.timeline.limited {
            room.start_over();
            room.older = news.timeline.prev_batch;
        }
        // The server counts by the user's rules: nothing in muted rooms, for example.
        is_news &= room.unread > 0;
        for (event, original) in timeline {
            if is_final && event.state_key.is_some() {
                continue;
            }
            self.signals.keep(id, &event);
            if room.add_new(&event) && is_news && event.sender != self.user.as_str() {
                self.news.store(true, Ordering::Relaxed);
            }
            if let Some(original) = original {
                room.keep_encrypted(&event.event_id, original);
            }
        }
        let encryption = room.encryption.clone();
        // Their devices have to be known before the next message goes out.
        let users: Vec<OwnedUserId> = if encryption.is_some() && room.members_complete {
            recipients(room)
        } else {
            Vec::new()
        };
        drop(rooms);

        if let Some(encryption) = encryption {
            self.remember_encryption(id, &encryption);
            let tracked = self
                .machine
                .update_tracked_users(users.iter().map(Deref::deref));
            if let Err(e) = self.block(tracked) {
                warn!("{id}: {e}");
            }
        }
    }

    /// Store that a room is encrypted, so that no later answer of the server can
    /// make us send in the clear.
    fn remember_encryption(&self, id: &RoomId, content: &serde_json::Value) {
        use matrix_sdk_crypto::store::types::RoomSettings;
        let Ok(content) = serde_json::from_value::<RoomEncryptionEventContent>(content.clone())
        else {
            return;
        };
        let mut settings = RoomSettings::default();
        settings.algorithm = content.algorithm.as_str().into();
        settings.session_rotation_period = content
            .rotation_period_ms
            .map(|ms| Duration::from_millis(ms.into()));
        settings.session_rotation_period_messages = content
            .rotation_period_msgs
            .and_then(|n| usize::try_from(u64::from(n)).ok());
        if let Err(e) = self.block(self.machine.set_room_settings(id, &settings)) {
            warn!("{id}: encryption settings: {e}");
        }
    }

    /// Read and decrypt an event. When the key is missing, the second value is the
    /// original, to try again later.
    fn read_event(&self, room: &RoomId, json: &str) -> Option<(Event, Option<String>)> {
        let event = parse(json)?;
        let is_deleted = event.unsigned.redacted_because.is_some();
        if event.kind != "m.room.encrypted" || event.state_key.is_some() || is_deleted {
            return Some((event, None));
        }
        match self.decrypt(room, json, &event) {
            Ok(decrypted) => Some((decrypted, None)),
            Err(e) => {
                info!("{room}: {} cannot be decrypted: {e}", event.event_id);
                Some((event, Some(json.into())))
            }
        }
    }

    fn decrypt(&self, room: &RoomId, json: &str, outer: &Event) -> Result<Event> {
        let raw: Raw<EncryptedEvent> = Raw::from_json_string(json.into()).map_err(internal)?;
        let decrypting = self.machine.decrypt_room_event(&raw, room, &DECRYPTION);
        let decrypted = self.block(decrypting)?;
        let json = decrypted.event.json().get();
        let mut event = parse(json).ok_or_else(|| internal("unreadable content"))?;
        // An encrypted event never is a state event, whatever is inside.
        event.state_key = None;
        event.unsigned = outer.unsigned.clone();
        Ok(event)
    }

    /// Try the unreadable messages of a room again. True if one became readable.
    pub(crate) fn decrypt_waiting(&self, id: &RoomId) -> bool {
        let rooms = self.rooms.lock().unwrap();
        let waiting = rooms.get(id).map(Room::undecrypted).unwrap_or_default();
        drop(rooms);
        let mut found = false;
        for (event_id, original) in waiting {
            if let Some((event, None)) = self.read_event(id, &original)
                && let Some(room) = self.rooms.lock().unwrap().get_mut(id)
            {
                self.signals.keep(id, &event);
                room.decrypted(&event_id, &event);
                found = true;
            }
        }
        found
    }

    // --- Rooms ---

    /// Invitations first, then the rooms with the latest messages.
    pub fn rooms(&self) -> Vec<RoomInfo> {
        let rooms = self.rooms.lock().unwrap();
        let mut list: Vec<RoomInfo> = rooms
            .iter()
            .map(|(id, room)| RoomInfo {
                id: id.clone(),
                name: room.display_name(self.user.as_str()),
                invited: room.invited,
                encrypted: room.encryption.is_some(),
                unread: room.unread,
                highlights: room.highlights,
                last: room.messages().last().cloned(),
            })
            .collect();
        list.sort_by_key(|r| {
            let time = r.last.as_ref().map_or(0, |m| m.time);
            std::cmp::Reverse((r.invited, time))
        });
        list
    }

    /// Look at a room. `None` if we are not in it.
    pub fn with_room<T>(&self, id: &RoomId, look: impl FnOnce(&Room) -> T) -> Option<T> {
        self.rooms.lock().unwrap().get(id).map(look)
    }

    /// Load a page of older messages. False at the beginning of the room.
    pub fn load_older(&self, id: &RoomId) -> Result<bool> {
        let from = self.with_room(id, |room| room.older.clone()).flatten();
        let Some(from) = from else {
            return Ok(false);
        };
        let mut request = get_message_events::v3::Request::backward(id.to_owned());
        request.from = Some(from.clone());
        request.limit = PAGE.into();
        request.filter.lazy_load_options = lazy_members();
        let response = self.api.call(request)?;
        let events = response.chunk.iter();
        let events: Vec<_> = events
            .filter_map(|event| self.read_event(id, event.json().get()))
            .collect();

        let ours = events.iter();
        let ours = ours.filter_map(|(event, _)| event.unsigned.transaction_id.as_ref());
        self.forget_unsent(ours.map(|transaction| outbox(id) + transaction));

        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(id) else {
            return Ok(false);
        };
        if room.older.as_ref() != Some(&from) {
            // The sync started the room over in the meantime.
            return Ok(true);
        }
        for event in response.state.iter().filter_map(|e| parse(e.json().get())) {
            // Older than what the sync said: only fills gaps.
            let user = event.state_key.as_deref().unwrap_or("");
            if event.kind == "m.room.member" && !room.knows_member(user) {
                room.set_state(&event);
            }
        }
        for (event, original) in events {
            room.add_older(&event);
            if let Some(original) = original {
                room.keep_encrypted(&event.event_id, original);
            }
        }
        room.older = response.end;
        Ok(room.older.is_some())
    }

    pub fn join(&self, id: &RoomId) -> Result<()> {
        self.api
            .call(join_room_by_id::v3::Request::new(id.to_owned()))?;
        Ok(())
    }

    /// Leave a room or turn down an invitation.
    /// People whose name or user ID contains the text.
    pub fn search_people(&self, text: &str) -> Result<Vec<(OwnedUserId, Option<String>)>> {
        let found = self
            .api
            .call(search_users::v3::Request::new(text.trim().into()))?;
        let people = found
            .results
            .into_iter()
            .map(|u| (u.user_id, u.display_name));
        Ok(people.filter(|(user, _)| *user != self.user).collect())
    }

    /// The display name of anybody, if the server tells it.
    pub fn name_of(&self, user: &UserId) -> Result<Option<String>> {
        let response = self
            .api
            .call(get_profile::v3::Request::new(user.to_owned()))?;
        let name = response.get("displayname").and_then(|v| v.as_str());
        Ok(name.map(String::from))
    }

    /// The chat with one person: the one there is, or a new encrypted one.
    pub fn start_chat(&self, with: &UserId) -> Result<OwnedRoomId> {
        let direct = self.account_data(GlobalAccountDataEventType::Direct)?;
        let mut direct: BTreeMap<String, Vec<OwnedRoomId>> = direct
            .and_then(|d| serde_json::from_str(d.get()).ok())
            .unwrap_or_default();
        let known = direct.entry(with.to_string()).or_default();
        {
            let rooms = self.rooms.lock().unwrap();
            if let Some(id) = known.iter().find(|id| rooms.contains_key(*id)) {
                return Ok(id.clone());
            }
        }
        let encryption = json!({
            "type": "m.room.encryption",
            "state_key": "",
            "content": {"algorithm": MEGOLM},
        });
        let mut request = create_room::v3::Request::new();
        request.is_direct = true;
        request.preset = Some(create_room::v3::RoomPreset::TrustedPrivateChat);
        request.invite = vec![with.to_owned()];
        request.initial_state = vec![Raw::from_json(to_raw_value(&encryption).map_err(internal)?)];
        let id = self.api.call(request)?.room_id;
        known.push(id.clone());
        let request = set_global_account_data::v3::Request::new_raw(
            self.user.clone(),
            GlobalAccountDataEventType::Direct,
            Raw::from_json(to_raw_value(&direct).map_err(internal)?),
        );
        // The room is there either way; it is only not marked as a direct chat.
        if let Err(e) = self.api.call(request) {
            warn!("list of direct chats: {e}");
        }
        Ok(id)
    }

    pub fn leave(&self, id: &RoomId) -> Result<()> {
        self.api.call(leave_room::v3::Request::new(id.to_owned()))?;
        Ok(())
    }

    /// Tell the others and our other devices that we have read everything.
    pub fn mark_read(&self, id: &RoomId) -> Result<()> {
        let newest = self.with_room(id, |room| {
            let mut messages = room.messages().iter().rev();
            messages.find(|m| !m.id.is_empty()).map(|m| m.id.clone())
        });
        let Some(newest) = newest.flatten() else {
            return Ok(());
        };
        let newest = ruma::EventId::parse(newest).map_err(internal)?;
        let mut request = set_read_marker::v3::Request::new(id.to_owned());
        request.fully_read = Some(newest.clone());
        request.read_receipt = Some(newest);
        self.api.call(request)?;
        if let Some(room) = self.rooms.lock().unwrap().get_mut(id) {
            room.unread = 0;
            room.highlights = 0;
        }
        Ok(())
    }

    // --- Sending ---

    /// Put a text into the room's messages, still unsent, and return its
    /// transaction ID for [`Self::keep_text`] and [`Self::deliver`].
    pub fn prepare_text(&self, id: &RoomId, text: &str) -> Option<String> {
        let transaction = TransactionId::new().to_string();
        let now = u64::from(MilliSecondsSinceUnixEpoch::now().get());
        let mut rooms = self.rooms.lock().unwrap();
        let room = rooms.get_mut(id)?;
        room.sending(&transaction, self.user.as_str(), now, text);
        Some(transaction)
    }

    /// Send a prepared text. The room's message shows the result.
    pub fn deliver(&self, id: &RoomId, transaction: &str, text: &str) -> Result<()> {
        // Most are stored already, then this writes nothing.
        if let Err(e) = self.keep_text(id, transaction, text) {
            warn!("keeping an unsent message: {e}");
        }
        let content = json!({"msgtype": "m.text", "body": text});
        let result = self.send_event(id, "m.room.message", &content, transaction);
        if result.is_ok() {
            self.forget_unsent([outbox(id) + transaction]);
        }
        if let Some(room) = self.rooms.lock().unwrap().get_mut(id) {
            room.sent(transaction, result.as_ref().ok().map(String::as_str));
        }
        result.map(|_| ())
    }

    /// Store a prepared text: from now on a power cut neither loses it nor makes it
    /// arrive twice. Do this at once, because [`Self::deliver`] can wait for the network.
    pub fn keep_text(&self, id: &RoomId, transaction: &str, text: &str) -> Result<()> {
        if self.forgotten.load(Ordering::SeqCst) {
            return Err(internal("logged out"));
        }
        let time = self.with_room(id, |room| {
            let mut messages = room.messages().iter().rev();
            messages
                .find(|m| m.transaction.as_deref() == Some(transaction))
                .map(|m| m.time)
        });
        let unsent = Unsent {
            time: time.flatten().unwrap_or_default(),
            text: text.into(),
        };
        let mut batch = Batch::default();
        let unsent = serde_json::to_vec(&unsent).map_err(internal)?;
        let key = outbox(id) + transaction;
        batch.put(key.clone(), unsent);
        self.kv.write(batch).map_err(internal)?;
        if self.forgotten.load(Ordering::SeqCst) {
            // It may have come after the store was wiped.
            self.forget_unsent([key]);
        }
        Ok(())
    }

    /// Writes nothing if there are none.
    fn forget_unsent(&self, keys: impl IntoIterator<Item = String>) {
        let mut batch = Batch::default();
        for key in keys {
            batch.delete(key);
        }
        if let Err(e) = self.kv.write(batch) {
            warn!("unsent messages: {e}");
        }
    }

    /// Show what was on its way out when the power went, for the user to send it
    /// again.
    fn restore_unsent(&self, id: &RoomId, room: &mut Room) {
        let prefix = outbox(id);
        let unsent = self.kv.scan(&prefix).into_iter();
        let unsent = unsent.filter_map(|(key, value)| {
            let transaction = key.strip_prefix(&prefix)?.to_string();
            Some((transaction, serde_json::from_slice::<Unsent>(&value).ok()?))
        });
        let mut unsent: Vec<_> = unsent.collect();
        unsent.sort_by_key(|(_, unsent)| unsent.time);
        for (transaction, unsent) in unsent {
            room.sending(&transaction, self.user.as_str(), unsent.time, &unsent.text);
            room.sent(&transaction, None);
        }
    }

    /// Remove a failed text from the room's messages; [`Self::forget_text`] is the other
    /// half. False if it is not there or on its way again.
    pub fn drop_unsent(&self, id: &RoomId, transaction: &str) -> bool {
        let mut rooms = self.rooms.lock().unwrap();
        rooms
            .get_mut(id)
            .is_some_and(|r| r.drop_unsent(transaction))
    }

    /// Remove a text from the store.
    pub fn forget_text(&self, id: &RoomId, transaction: &str) {
        self.forget_unsent([outbox(id) + transaction]);
    }

    /// Take a failed text up again, for [`Self::deliver`].
    pub fn retry_text(&self, id: &RoomId, transaction: &str) -> Option<String> {
        self.rooms.lock().unwrap().get_mut(id)?.retry(transaction)
    }

    pub fn send_text(&self, id: &RoomId, text: &str) -> Result<()> {
        let transaction = self.prepare_text(id, text);
        let transaction = transaction.ok_or_else(|| internal("not in this room"))?;
        self.deliver(id, &transaction, text)
    }

    // --- Changing our own messages ---

    /// Show a new text for one of our messages, for [`Self::deliver_edit`]. `None` if the
    /// message is not there, has no text or is being changed already.
    pub fn prepare_edit(&self, id: &RoomId, event_id: &str, text: &str) -> Option<Edit> {
        let mut rooms = self.rooms.lock().unwrap();
        let transaction = TransactionId::new();
        let room = rooms.get_mut(id)?;
        room.edit(event_id, self.user.as_str(), transaction.as_str(), text)
    }

    /// Take an edit that failed up again, for [`Self::deliver_edit`].
    pub fn retry_edit(&self, id: &RoomId, transaction: &str) -> Option<Edit> {
        let mut rooms = self.rooms.lock().unwrap();
        rooms.get_mut(id)?.retry_edit(transaction)
    }

    /// Show the old text again after an edit failed. False if there is none.
    pub fn drop_edit(&self, id: &RoomId, transaction: &str) -> bool {
        let mut rooms = self.rooms.lock().unwrap();
        rooms.get_mut(id).is_some_and(|r| r.drop_edit(transaction))
    }

    /// Send a prepared edit. If that fails, the message shows it too.
    pub fn deliver_edit(&self, id: &RoomId, edit: &Edit) -> Result<()> {
        let result = edit.content().ok_or_else(|| internal("not a text"));
        let result = result
            .and_then(|content| self.send_event(id, "m.room.message", &content, &edit.transaction));
        self.changed(id, &edit.event_id, &edit.transaction, result.map(|_| ()))
    }

    /// Mark one of our messages as about to be deleted, and return the transaction for
    /// [`Self::deliver_deletion`].
    pub fn prepare_deletion(&self, id: &RoomId, event_id: &str) -> Option<String> {
        let mut rooms = self.rooms.lock().unwrap();
        let transaction = TransactionId::new().to_string();
        let room = rooms.get_mut(id)?;
        room.delete(event_id, self.user.as_str(), &transaction)
            .then_some(transaction)
    }

    /// Delete a message for everybody. If that fails, it stays.
    pub fn deliver_deletion(&self, id: &RoomId, event_id: &str, transaction: &str) -> Result<()> {
        let result = self.redact_with_edits(id, event_id, transaction);
        self.changed(id, event_id, transaction, result)
    }

    /// An error does not count if the sync has already brought the change.
    fn changed(
        &self,
        id: &RoomId,
        event_id: &str,
        transaction: &str,
        result: Result<()>,
    ) -> Result<()> {
        let mut rooms = self.rooms.lock().unwrap();
        let waits = rooms
            .get_mut(id)
            .is_none_or(|r| r.changed(event_id, transaction, result.is_ok()));
        if waits { result } else { Ok(()) }
    }

    /// The server only empties the one event that is named. Edits are events of their own
    /// and contain the text as well.
    fn redact_with_edits(&self, id: &RoomId, event_id: &str, transaction: &str) -> Result<()> {
        let event_id = EventId::parse(event_id).map_err(internal)?;
        // Before the message is gone: a failure up to here changes nothing.
        let edits = self.edits_of(id, &event_id)?;
        self.redact(id, event_id, transaction)?;
        for edit in edits {
            // The message is gone already: nobody can ask for this a second time.
            let transaction = TransactionId::new();
            let mut tries = 0;
            while let Err(e) = self.redact(id, edit.clone(), transaction.as_str()) {
                tries += 1;
                if tries == REDACT_TRIES || !e.is_temporary() {
                    return Err(e);
                }
                let wait = match &e {
                    Error::Server(e) => e.retry_after,
                    _ => None,
                };
                std::thread::sleep(wait.unwrap_or(REDACT_PAUSE).min(REDACT_PAUSE));
            }
        }
        Ok(())
    }

    fn redact(&self, id: &RoomId, event_id: OwnedEventId, transaction: &str) -> Result<()> {
        let request = redact_event::v3::Request::new(id.to_owned(), event_id, transaction.into());
        self.api.call(request)?;
        Ok(())
    }

    /// Our edits of a message of ours.
    fn edits_of(&self, id: &RoomId, event_id: &EventId) -> Result<Vec<OwnedEventId>> {
        let mut edits = Vec::new();
        let mut from = None;
        loop {
            let mut request = get_relating_events_with_rel_type::v1::Request::new(
                id.to_owned(),
                event_id.to_owned(),
                RelationType::Replacement,
            );
            request.from = from;
            let page = match self.api.call(request) {
                // Servers from before 2022.
                Err(Error::Server(e)) if e.code == "M_UNRECOGNIZED" => return Ok(edits),
                page => page?,
            };
            let events = page.chunk.iter().filter_map(|e| parse(e.json().get()));
            let ours = events.filter(|e| {
                e.sender == self.user.as_str() && e.unsigned.redacted_because.is_none()
            });
            edits.extend(ours.filter_map(|e| EventId::parse(e.event_id).ok()));
            from = page.next_batch;
            if from.is_none() {
                return Ok(edits);
            }
        }
    }

    /// Either the server says so, or it did once.
    pub fn is_encrypted(&self, id: &RoomId) -> Result<bool> {
        let in_sync = self.with_room(id, |room| room.encryption.is_some());
        let stored = self.block(self.machine.room_settings(id))?;
        Ok(in_sync == Some(true) || stored.is_some())
    }

    /// Send any event, encrypted if the room is. Returns its ID.
    pub fn send_event(
        &self,
        id: &RoomId,
        kind: &str,
        content: &serde_json::Value,
        transaction: &str,
    ) -> Result<String> {
        self.send_sticky_event(id, kind, content, transaction, None)
    }

    /// Like [`Self::send_event`]. For the duration the server also hands the event
    /// to clients that missed it (MSC4354); one that cannot do that ignores it.
    pub fn send_sticky_event(
        &self,
        id: &RoomId,
        kind: &str,
        content: &serde_json::Value,
        transaction: &str,
        sticky: Option<Duration>,
    ) -> Result<String> {
        let content: Raw<AnyMessageLikeEventContent> =
            Raw::from_json(to_raw_value(content).map_err(internal)?);
        let (kind, content) = if self.is_encrypted(id)? {
            ("m.room.encrypted", self.encrypt(id, kind, &content)?)
        } else {
            (kind, content)
        };
        let mut request = send_message_event::v3::Request::new_raw(
            id.to_owned(),
            transaction.into(),
            kind.into(),
            content,
        );
        request.sticky_duration_ms =
            sticky.map(|d| StickyDurationMs::new_clamped(d.as_millis() as u32));
        Ok(self.api.call(request)?.event_id.to_string())
    }

    fn encrypt(
        &self,
        id: &RoomId,
        kind: &str,
        content: &Raw<AnyMessageLikeEventContent>,
    ) -> Result<Raw<AnyMessageLikeEventContent>> {
        let _sending = self.sending.lock();
        let (users, settings) = self.recipients(id)?;
        self.open_sessions(&users)?;
        let users = || users.iter().map(Deref::deref);
        for request in self.block(self.machine.share_room_key(id, users(), settings))? {
            let response = self.api.call(send_event_to_device::v3::Request::new_raw(
                request.event_type.clone(),
                request.txn_id.clone(),
                request.messages.clone(),
            ))?;
            let sent = self
                .machine
                .mark_request_as_sent(&request.txn_id, &response);
            self.block(sent)?;
            self.trust.new_keys.store(true, Ordering::Relaxed);
        }
        let encrypted = self.machine.encrypt_room_event_raw(id, kind, content);
        Ok(self.block(encrypted)?.content.cast_unchecked())
    }

    /// Get to know the devices of these users, so that something can be encrypted
    /// for them. Needs the lock `sending`.
    pub(crate) fn open_sessions(&self, users: &[OwnedUserId]) -> Result<()> {
        let users = || users.iter().map(Deref::deref);
        self.block(self.machine.update_tracked_users(users()))?;
        self.send_outgoing()?;
        if let Some((request_id, request)) =
            self.block(self.machine.get_missing_sessions(users()))?
        {
            let response = self.api.call(request)?;
            self.block(self.machine.mark_request_as_sent(&request_id, &response))?;
        }
        Ok(())
    }

    /// Everybody who gets the key of a message, and how it is encrypted.
    fn recipients(&self, id: &RoomId) -> Result<(Vec<OwnedUserId>, EncryptionSettings)> {
        self.load_members(id)?;
        self.known_recipients(id)
    }

    /// Get the complete member list once. The sync keeps it up to date.
    pub fn load_members(&self, id: &RoomId) -> Result<()> {
        let complete = self.with_room(id, |room| room.members_complete);
        if complete.ok_or_else(|| internal("not in this room"))? {
            return Ok(());
        }
        let mut request = get_member_events::v3::Request::new(id.to_owned());
        // As of the last sync, so that the next one continues from there.
        request.at = self.since.lock().unwrap().clone();
        let members = self.api.call(request)?;
        if let Some(room) = self.rooms.lock().unwrap().get_mut(id) {
            for member in members.chunk.iter().filter_map(|e| parse(e.json().get())) {
                room.set_state(&member);
            }
            room.members_complete = true;
        }
        Ok(())
    }

    fn known_recipients(&self, id: &RoomId) -> Result<(Vec<OwnedUserId>, EncryptionSettings)> {
        let room = self.with_room(id, |room| {
            let visibility = room.history_visibility.clone();
            (recipients(room), room.encryption.clone(), visibility)
        });
        let (users, encryption, visibility) = room.ok_or_else(|| internal("not in this room"))?;
        let encryption = encryption.ok_or_else(|| internal("encryption settings are missing"))?;
        let encryption: RoomEncryptionEventContent =
            serde_json::from_value(encryption).map_err(internal)?;
        if encryption.algorithm.as_str() != MEGOLM {
            return Err(internal(format!(
                "unknown encryption {}",
                encryption.algorithm
            )));
        }
        let visibility = visibility.map_or(HistoryVisibility::Shared, |v| v.as_str().into());
        let settings = EncryptionSettings::new(encryption, visibility, CollectStrategy::default());
        Ok((users, settings))
    }

    /// Send what the encryption wants to tell or ask the server: our keys, questions
    /// for the keys of others.
    pub(crate) fn send_outgoing(&self) -> Result<()> {
        let _outgoing = self.outgoing.lock();
        for request in self.block(self.machine.outgoing_requests())? {
            match self.send_request(&request) {
                // Too many one-time keys on the server are no reason to stop
                // everything else: these requests come before every message.
                Err(Error::Server(e)) if e.code == "M_TOO_LARGE" => {
                    warn!("our keys: {}", e.message)
                }
                result => result?,
            }
        }
        Ok(())
    }

    pub(crate) fn send_request(&self, request: &OutgoingRequest) -> Result<()> {
        let id = request.request_id();
        let machine = &self.machine;
        match request.request() {
            AnyOutgoingRequest::KeysUpload(r) => {
                let response = self.api.call(r.clone())?;
                self.block(machine.mark_request_as_sent(id, &response))
            }
            AnyOutgoingRequest::KeysQuery(r) => {
                let mut request = get_keys::v3::Request::new();
                request.device_keys = r.device_keys.clone();
                let response = self.api.call(request)?;
                self.block(machine.mark_request_as_sent(id, &response))
            }
            AnyOutgoingRequest::KeysClaim(r) => {
                let response = self.api.call(r.clone())?;
                self.block(machine.mark_request_as_sent(id, &response))
            }
            AnyOutgoingRequest::ToDeviceRequest(r) => {
                let response = self.api.call(send_event_to_device::v3::Request::new_raw(
                    r.event_type.clone(),
                    r.txn_id.clone(),
                    r.messages.clone(),
                ))?;
                self.block(machine.mark_request_as_sent(id, &response))
            }
            AnyOutgoingRequest::SignatureUpload(r) => {
                let response = self.api.call(r.clone())?;
                self.block(machine.mark_request_as_sent(id, &response))
            }
            AnyOutgoingRequest::RoomMessage(r) => {
                let request = send_message_event::v3::Request::new(
                    r.room_id.clone(),
                    r.txn_id.clone(),
                    &*r.content,
                );
                let response = self.api.call(request.map_err(internal)?)?;
                self.block(machine.mark_request_as_sent(id, &response))
            }
        }
    }
}

fn recipients(room: &Room) -> Vec<OwnedUserId> {
    let users = room.recipients();
    users.filter_map(|u| UserId::parse(u).ok()).collect()
}

fn lazy_members() -> LazyLoadOptions {
    LazyLoadOptions::Enabled {
        include_redundant_members: false,
    }
}

/// Keeps the answers small: the board has 32 MB of memory.
fn filter(messages: u32) -> FilterDefinition {
    use ruma::api::client::filter::{Filter, RoomEventFilter};
    let mut filter = FilterDefinition::empty();
    filter.presence = Filter::ignore_all();
    filter.account_data = Filter::ignore_all();
    filter.room.account_data = RoomEventFilter::ignore_all();
    // Without the receipts the server does not say when we read a room on another
    // device, and the room would stay unread here.
    filter.room.ephemeral.types = Some(vec!["m.receipt".into()]);
    filter.room.state.types = Some(STATE_TYPES.map(String::from).to_vec());
    filter.room.state.lazy_load_options = lazy_members();
    filter.room.timeline.limit = Some(messages.into());
    filter.room.timeline.lazy_load_options = lazy_members();
    filter
}
