//! The calls of the shell, and an example for the tasks a call needs.

mod media;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use p4m_client::api::{Error, Result};
use p4m_client::client::Client;
use p4m_client::signal::Signal;
use p4m_rtc::keys::{MediaKeys, News};
use p4m_rtc::member::{Intent, Member, Own, members};
use p4m_rtc::presence::Presence;
use p4m_rtc::ring::{self, Kind};
use p4m_rtc::{now, transport};
use ruma::{OwnedRoomId, RoomId};
use sha2::{Digest, Sha256};

/// The longest pause of a task, to notice the end of the call.
const PAUSE: Duration = Duration::from_millis(200);

pub struct Calls {
    client: Arc<Client>,
    active: Mutex<Option<Arc<Active>>>,
    ringing: Mutex<Option<ring::Call>>,
}

/// The call we are in.
struct Active {
    room: OwnedRoomId,
    presence: Mutex<Presence<p4m_rtc::presence::InState>>,
    /// For the task with the keys.
    signals: Mutex<Vec<Signal>>,
    /// The event ID of our notification.
    notification: Mutex<Option<String>>,
    over: AtomicBool,
    /// All that came so far, for media that starts later.
    keys: Mutex<Vec<News>>,
    media: Mutex<Option<media::Media>>,
}

fn seen(client: &Client, room: &RoomId) -> Vec<Member> {
    client
        .with_room(room, |room| members(room, now()))
        .unwrap_or_default()
}

fn hash(key: &[u8]) -> String {
    let hash = Sha256::digest(key);
    hash[..8].iter().map(|b| format!("{b:02x}")).collect()
}

impl Calls {
    pub fn new(client: Arc<Client>) -> Self {
        Self {
            client,
            active: Default::default(),
            ringing: Default::default(),
        }
    }

    /// Join the call of a room or start one. The others are told only by the first.
    pub fn join(&self, room: &RoomId, tell: &str) -> Result<()> {
        self.hang_up()?;
        let client = &self.client;
        let Some(transport) = transport::discover(client)? else {
            return Err(Error::Protocol("the homeserver has no LiveKit".into()));
        };
        let own = Own {
            user: client.user().to_string(),
            device: client.device().into(),
            intent: Intent::Audio,
            transport,
        };
        client.load_members(room)?;
        let first = seen(client, room).is_empty();
        let clock = Instant::now();
        let mut keys =
            MediaKeys::new(client.clone(), room.to_owned(), own.clone(), Duration::ZERO)?;
        let mut presence = Presence::new(client.clone(), room.to_owned(), own);
        presence.step(clock.elapsed(), &seen(client, room))?;
        println!("in the call");
        let kind = match tell {
            "ring" => Some(Kind::Ring),
            "message" => Some(Kind::Message),
            _ => None,
        };
        let notification = match (presence.event_id(), kind) {
            (Some(membership), Some(kind)) if first => {
                Some(ring::call(client, room, membership, kind, Intent::Audio)?)
            }
            _ => None,
        };
        let active = Arc::new(Active {
            room: room.to_owned(),
            presence: Mutex::new(presence),
            signals: Default::default(),
            notification: Mutex::new(notification),
            over: AtomicBool::new(false),
            keys: Default::default(),
            media: Default::default(),
        });
        *self.active.lock().unwrap() = Some(active.clone());

        // Stays in the call. Must not be late, so it does nothing else.
        let (client, call) = (self.client.clone(), active.clone());
        std::thread::spawn(move || {
            while !call.over.load(Ordering::Relaxed) {
                let mut presence = call.presence.lock().unwrap();
                if call.over.load(Ordering::Relaxed) {
                    return;
                }
                let step = presence.step(clock.elapsed(), &seen(&client, &call.room));
                drop(presence);
                match step {
                    Ok(wait) => std::thread::sleep(wait.min(PAUSE)),
                    Err(e) => {
                        println!("thrown out of the call: {e}");
                        call.over.store(true, Ordering::Relaxed);
                    }
                }
            }
        });

        // Exchanges the keys.
        let client = self.client.clone();
        std::thread::spawn(move || {
            let mut before = Vec::new();
            while !active.over.load(Ordering::Relaxed) {
                let signals = std::mem::take(&mut *active.signals.lock().unwrap());
                let members = seen(&client, &active.room);
                let (news, wait) = keys.step(&signals, &members, clock.elapsed());
                for key in news {
                    let whose = if key.own { "own" } else { "their" };
                    println!(
                        "{whose} key {} of {}:{}: {}",
                        key.index,
                        key.user,
                        key.device,
                        hash(key.key.as_bytes())
                    );
                    let media = active.media.lock().unwrap();
                    if let Some(media) = &*media {
                        media.set_key(&key);
                    }
                    active.keys.lock().unwrap().push(key);
                }
                let ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
                if ids != before {
                    println!("members: {}", ids.join(" "));
                    before = ids;
                }
                std::thread::sleep(wait.min(PAUSE));
            }
        });
        Ok(())
    }

    /// Called after every sync.
    pub fn synced(&self) {
        let active = self.active.lock().unwrap().clone();
        for signal in self.client.take_signals() {
            match ring::hear(&self.client, &signal) {
                Ok(Some(call)) => {
                    println!("{} calls: {:?}, {:?}", call.caller, call.kind, call.intent);
                    *self.ringing.lock().unwrap() = Some(call);
                }
                Ok(None) => {}
                Err(e) => println!("call: {e}"),
            }
            let mut ringing = self.ringing.lock().unwrap();
            let ours = |user: &str| user == self.client.user();
            if let Some(call) = &*ringing
                && ring::declined(&signal, &call.id).is_some_and(ours)
            {
                println!("the call was declined here");
                *ringing = None;
            }
            drop(ringing);
            let Some(active) = &active else {
                continue;
            };
            if let Some(id) = &*active.notification.lock().unwrap()
                && let Some(user) = ring::declined(&signal, id)
            {
                println!("{user} declines the call");
            }
            active.signals.lock().unwrap().push(signal);
        }
        let mut ringing = self.ringing.lock().unwrap();
        if let Some(call) = &*ringing {
            let user = self.client.user().as_str();
            let over = |room: &_| call.is_over(room, user, now());
            if self.client.with_room(&call.room, over) != Some(false) {
                println!("the call no longer rings");
                *ringing = None;
            }
        }
    }

    /// Who is in the call of a room.
    pub fn who(&self, room: &RoomId) {
        for member in seen(&self.client, room) {
            println!("in the call: {} {:?}", member.id, member.identities());
        }
    }

    /// Get the token for LiveKit both ways. The token itself is not printed.
    pub fn token(&self) -> Result<()> {
        let Some(active) = self.active.lock().unwrap().clone() else {
            return Err(Error::Internal("no call".into()));
        };
        let own = active.presence.lock().unwrap().own().clone();
        let mut service_only = own.transport.clone();
        service_only.url = None;
        for transport in [&own.transport, &service_only] {
            let role = transport::Role::Send;
            let user = self.client.user();
            match transport::access(&self.client, &active.room, &own, transport, user, role) {
                Ok(access) => println!(
                    "token for {} as {}, may send: {}",
                    access.url, access.identity, access.may_send
                ),
                Err(e) => println!("no token: {e}"),
            }
        }
        Ok(())
    }

    /// Send and receive sound and picture in the call we are in.
    pub fn media(&self, folder: &str) -> Result<()> {
        let Some(active) = self.active.lock().unwrap().clone() else {
            return Err(Error::Internal("no call".into()));
        };
        let own = active.presence.lock().unwrap().own().clone();
        let (user, role) = (self.client.user(), transport::Role::Send);
        let access =
            transport::access(&self.client, &active.room, &own, &own.transport, user, role)?;
        let encrypted = self.client.is_encrypted(&active.room)?;
        // Locked, so that no key comes in between.
        let mut media = active.media.lock().unwrap();
        let started = media::Media::start(&access, encrypted, Path::new(folder))?;
        for key in &*active.keys.lock().unwrap() {
            started.set_key(key);
        }
        if let Some(last) = media.replace(started) {
            last.leave();
        }
        Ok(())
    }

    pub fn decline(&self) -> Result<()> {
        let call = self.ringing.lock().unwrap().clone();
        match call {
            Some(call) => call.decline(&self.client),
            None => Err(Error::Internal("nobody calls".into())),
        }
    }

    pub fn hang_up(&self) -> Result<()> {
        let Some(active) = self.active.lock().unwrap().take() else {
            return Ok(());
        };
        active.over.store(true, Ordering::Relaxed);
        if let Some(media) = active.media.lock().unwrap().take() {
            media.leave();
        }
        active.presence.lock().unwrap().leave()
    }
}
