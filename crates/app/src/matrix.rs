//! The Matrix client in tasks of its own.
//!
//! One task does what the screens ask for, one at a time and in order; another one
//! waits for news from the server. Both report with [`Update`]s, and the screens
//! then read the rooms from the client. A third one stores what the user writes,
//! which must not wait for the other two.

use p4m_core::channel::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use log::{info, warn};
use p4m_client::api::{CERTIFICATE, Error, Http, ServerError};
use p4m_client::client::Client;
use p4m_client::media::PictureError;
use p4m_client::room::{Edit, Image};
use p4m_client::trust::{Trust, Verification};
use p4m_core::kv::Kv;
use p4m_core::picture::JpegUnit;
use p4m_livekit::crypt::Codec;
use p4m_livekit::run::Net;
use ruma::{OwnedRoomId, RoomId, UserId};

use crate::calls::{self, Calls, Camera, Hearing, Player, Speaking, View};
use crate::pictures::{Loader, Picture};

/// How long the server may hold a request for news.
const POLL: Duration = Duration::from_secs(30);
const LONGEST_PAUSE: Duration = Duration::from_secs(30);

/// What the firmware and the simulator do differently.
pub trait Host: Send + Sync + 'static {
    fn http(&self) -> Arc<dyn Http>;
    /// Run something in a new task with a large stack.
    fn spawn(&self, name: &'static str, work: Box<dyn FnOnce() + Send>);
    /// Hand an update to the task of the screens.
    fn report(&self, update: Update);
    /// Connections for the media of calls.
    fn net(&self) -> Arc<dyn Net>;
    /// Give a call the loudspeaker and the microphones, in tasks of its own. There is
    /// only one at a time.
    fn converse(&self, hearing: Hearing, speaking: Speaking);
    /// Switch the camera on, show its picture on the screen and give it to `send`. It is
    /// off again when the result is dropped.
    fn camera(
        &self,
        send: Box<dyn FnMut(calls::Picture) + Send>,
    ) -> Result<Box<dyn Camera>, String>;
    /// Whether [`Self::player`] can show such a video.
    fn plays(&self, codec: Codec) -> bool;
    /// Show the video of somebody else. `want_key_frame` asks for a picture that stands
    /// for itself.
    fn player(&self, want_key_frame: Box<dyn FnMut() + Send>) -> Option<Box<dyn Player>>;
    /// What came too late since the last time because there is not enough time for
    /// everything.
    fn late(&self) -> calls::Late;
    /// Begin or stop to ring ([`p4m_sound::tones::Tone::Ring`]).
    fn ring(&self, on: bool);
    /// A decoder for JPEGs that is faster than the software.
    fn jpeg_unit(&self) -> Option<Arc<dyn JpegUnit>> {
        None
    }
}

#[derive(Debug, Clone)]
pub enum Update {
    /// The login did not work.
    LoginFailed(String),
    /// Logged in, but nothing has been loaded yet.
    LoggedIn,
    /// The rooms are there.
    Loaded,
    /// Something in the rooms or messages is different.
    Changed,
    /// Somebody has written, see [`Client::take_news`].
    Message,
    /// Whether the server answers.
    Online(bool),
    /// Older messages of this room were loaded.
    Older(OwnedRoomId),
    /// Something the user wanted did not work.
    Failed(String),
    /// Whether others trust this device, and whether it uses the backup of the
    /// message keys.
    Trust(Trust, bool),
    /// The verification with another device went on.
    Verification(Verification),
    /// The recovery key was right, or why it did not work.
    Recovered(Result<(), String>),
    /// People that were searched for: user ID and name.
    People(Result<Vec<(String, String)>, String>),
    ChatStarted(OwnedRoomId),
    /// The result of [`Matrix::load_picture`].
    Picture {
        key: String,
        large: bool,
        picture: Result<Picture, Arc<PictureError>>,
    },
    /// Something about the call is different; `None` when there is none any more.
    Call(Option<View>),
    /// The login is gone, for a reason if the user did not ask for it.
    LoggedOut(Option<String>),
}

enum Command {
    NetworkIsUp,
    Login {
        server: String,
        user: String,
        password: String,
    },
    Deliver {
        room: OwnedRoomId,
        transaction: String,
        text: String,
    },
    Edit(OwnedRoomId, Edit),
    Delete {
        room: OwnedRoomId,
        event_id: String,
        transaction: String,
    },
    Older(OwnedRoomId),
    MarkRead(OwnedRoomId),
    Join(OwnedRoomId),
    Leave(OwnedRoomId),
    RequestVerification,
    AcceptVerification,
    FinishVerification(bool),
    CloseVerification,
    Recover(String),
    Search(String),
    StartChat(String),
    /// Exchange message keys with the backup, and delete old ones if they fill the store.
    ExchangeKeys,
    Decline(p4m_rtc::ring::Call),
    Logout,
}

/// What happens in the store for the user's own texts.
enum Outbox {
    /// Just written: store it, then send it.
    Keep {
        client: Arc<Client>,
        room: OwnedRoomId,
        transaction: String,
        text: String,
    },
    /// Failed, and the user does not want it any more.
    Drop {
        client: Arc<Client>,
        room: OwnedRoomId,
        transaction: String,
    },
}

struct Shared {
    host: Arc<dyn Host>,
    kv: Arc<Kv>,
    /// What the user's other devices call this one.
    device_name: String,
    client: Mutex<Option<Arc<Client>>>,
    /// Counts how often the network came up, to end a pause early.
    network: (Mutex<u32>, Condvar),
    commands: Sender<Command>,
    outbox: Sender<Outbox>,
    /// `Command::ExchangeKeys` is on its way.
    exchanging: AtomicBool,
    /// The user knows that new message keys do not fit into the store.
    told_full: AtomicBool,
    /// What the screens know already.
    reported: Mutex<(Option<(Trust, bool)>, Option<Verification>)>,
    calls: Arc<Calls>,
    pictures: Arc<Loader>,
}

/// The screens' side of the Matrix tasks.
#[derive(Clone)]
pub struct Matrix {
    shared: Arc<Shared>,
}

impl Matrix {
    /// Start the task. It does nothing before [`Self::network_is_up`].
    pub fn start(host: Arc<dyn Host>, kv: Arc<Kv>, device_name: String) -> Self {
        let (commands, inbox) = channel();
        let (outbox, texts) = channel();
        let calls = Calls::new(host.clone());
        let shared = Arc::new(Shared {
            host: host.clone(),
            kv,
            device_name,
            client: Default::default(),
            network: Default::default(),
            commands,
            outbox,
            exchanging: Default::default(),
            told_full: Default::default(),
            reported: Default::default(),
            pictures: Loader::new(host.clone(), calls.clone()),
            calls,
        });
        let worker = Worker {
            shared: shared.clone(),
            retry: None,
            failures: 0,
        };
        host.spawn("matrix", Box::new(move || worker.run(inbox)));
        let to = shared.clone();
        host.spawn("outbox", Box::new(move || keep_texts(&to, texts)));
        Self { shared }
    }

    fn send(&self, command: Command) {
        let _ = self.shared.commands.send(command);
    }

    pub fn network_is_up(&self) {
        let (count, wake) = &self.shared.network;
        *count.lock().unwrap() += 1;
        wake.notify_all();
        self.shared.calls.network_is_up();
        self.send(Command::NetworkIsUp);
    }

    /// Whether somebody is logged in, even if the server was not reached yet.
    pub fn has_login(&self) -> bool {
        Client::has_session(&self.shared.kv)
    }

    pub fn client(&self) -> Option<Arc<Client>> {
        self.shared.client()
    }

    pub fn login(&self, server: String, user: String, password: String) {
        self.send(Command::Login {
            server,
            user,
            password,
        });
    }

    /// Put the text on the screen at once, store it and send it when its turn comes.
    pub fn send_text(&self, room: &OwnedRoomId, text: String) {
        let Some(client) = self.client() else { return };
        if let Some(transaction) = client.prepare_text(room, &text) {
            let _ = self.shared.outbox.send(Outbox::Keep {
                client,
                room: room.clone(),
                transaction,
                text,
            });
        }
    }

    /// Take a message that failed off the screen and out of the store, or show the old text
    /// again if it was an edit.
    pub fn drop_unsent(&self, room: &OwnedRoomId, transaction: &str) {
        let Some(client) = self.client() else { return };
        if !client.drop_edit(room, transaction) && client.drop_unsent(room, transaction) {
            let _ = self.shared.outbox.send(Outbox::Drop {
                client,
                room: room.clone(),
                transaction: transaction.into(),
            });
        }
    }

    pub fn retry(&self, room: &OwnedRoomId, transaction: &str) {
        let Some(client) = self.client() else { return };
        if let Some(text) = client.retry_text(room, transaction) {
            self.deliver(room, transaction.into(), text);
        } else if let Some(edit) = client.retry_edit(room, transaction) {
            self.send(Command::Edit(room.clone(), edit));
        }
    }

    /// Give one of our messages a new text: at once on the screen, then on the server.
    /// False if that is not possible (any more). An edit is not stored: when the power goes
    /// before the server has it, the old text stays.
    pub fn edit(&self, room: &OwnedRoomId, event_id: &str, text: &str) -> bool {
        let client = self.client();
        let edit = client.and_then(|c| c.prepare_edit(room, event_id, text));
        let edit = edit.map(|edit| self.send(Command::Edit(room.clone(), edit)));
        edit.is_some()
    }

    /// Delete one of our messages for everybody.
    pub fn delete(&self, room: &OwnedRoomId, event_id: &str) {
        let client = self.client();
        if let Some(transaction) = client.and_then(|c| c.prepare_deletion(room, event_id)) {
            self.send(Command::Delete {
                room: room.clone(),
                event_id: event_id.into(),
                transaction,
            });
        }
    }

    fn deliver(&self, room: &OwnedRoomId, transaction: String, text: String) {
        self.send(Command::Deliver {
            room: room.clone(),
            transaction,
            text,
        });
    }

    /// Load and decode a picture in a task of its own, the latest one first. The key
    /// comes back with [`Update::Picture`].
    pub fn load_picture(&self, key: String, image: Image, large: bool) {
        if let Some(client) = self.client() {
            self.shared.pictures.load(client, key, image, large);
        }
    }

    /// Nobody looks at the pictures any more that wait to be loaded.
    pub fn forget_pictures(&self) {
        self.shared.pictures.clear();
    }

    pub fn load_older(&self, room: &OwnedRoomId) {
        self.send(Command::Older(room.clone()));
    }

    pub fn mark_read(&self, room: &OwnedRoomId) {
        self.send(Command::MarkRead(room.clone()));
    }

    pub fn join(&self, room: &OwnedRoomId) {
        self.send(Command::Join(room.clone()));
    }

    pub fn leave(&self, room: &OwnedRoomId) {
        self.send(Command::Leave(room.clone()));
    }

    /// Ask the user's other devices to verify this one.
    pub fn request_verification(&self) {
        self.send(Command::RequestVerification);
    }

    pub fn accept_verification(&self) {
        self.send(Command::AcceptVerification);
    }

    /// Whether both devices show the same pictures.
    pub fn finish_verification(&self, same: bool) {
        self.send(Command::FinishVerification(same));
    }

    pub fn close_verification(&self) {
        self.send(Command::CloseVerification);
    }

    /// Verify with the recovery key.
    pub fn recover(&self, key: String) {
        self.send(Command::Recover(key));
    }

    pub fn search(&self, text: String) {
        self.send(Command::Search(text));
    }

    pub fn start_chat(&self, user: String) {
        self.send(Command::StartChat(user));
    }

    pub fn logout(&self) {
        self.send(Command::Logout);
    }

    /// Call the others in a room or join their call, with the camera or without. What
    /// happens then comes as [`Update::Call`].
    pub fn call(&self, room: &RoomId, camera: bool) {
        if let Some(client) = self.client() {
            self.shared.calls.start(client, room, camera);
        }
    }

    /// Take the call that rings.
    pub fn accept_call(&self, camera: bool) {
        if let Some(room) = self.shared.calls.ringing() {
            self.call(&room, camera);
        }
    }

    /// Switch the camera on or off during a call.
    pub fn camera(&self, on: bool) {
        self.shared.calls.camera(on);
    }

    /// Whether the call covers the screen or is only in the corner.
    pub fn cover_screen(&self, covers: bool) {
        self.shared.calls.cover_screen(covers);
    }

    pub fn decline_call(&self) {
        if let Some(call) = self.shared.calls.decline() {
            self.send(Command::Decline(call));
        }
    }

    pub fn hang_up(&self) {
        self.shared.calls.hang_up();
    }

    /// The others do not hear us.
    pub fn mute(&self, muted: bool) {
        self.shared.calls.mute(muted);
    }

    /// Ring or not, see [`Host::ring`].
    pub fn ring(&self, on: bool) {
        self.shared.host.ring(on);
    }

    pub fn calls(&self) -> &Calls {
        &self.shared.calls
    }
}

impl Shared {
    fn client(&self) -> Option<Arc<Client>> {
        self.client.lock().unwrap().clone()
    }

    fn is_current(&self, client: &Arc<Client>) -> bool {
        self.client().is_some_and(|c| Arc::ptr_eq(&c, client))
    }

    fn set_client(self: &Arc<Self>, client: Client) {
        let client = Arc::new(client);
        *self.client.lock().unwrap() = Some(client.clone());
        *self.reported.lock().unwrap() = Default::default();
        self.told_full.store(false, Ordering::Relaxed);
        self.host.report(Update::LoggedIn);
        let shared = self.clone();
        self.host
            .spawn("sync", Box::new(move || follow(&shared, &client)));
    }

    /// The server no longer knows this login.
    fn logged_out(&self, client: &Arc<Client>) {
        {
            let mut current = self.client.lock().unwrap();
            if !current.as_ref().is_some_and(|c| Arc::ptr_eq(c, client)) {
                return;
            }
            *current = None;
        }
        warn!("the server ended this login");
        self.calls.close();
        if let Err(e) = client.forget() {
            warn!("erasing the login: {e}");
        }
        let reason = "Dieses Gerät wurde abgemeldet. Bitte neu anmelden.";
        self.host.report(Update::LoggedOut(Some(reason.into())));
    }

    /// Tell the screens what is new about the trust in this device.
    fn report_trust(&self, client: &Client) {
        let trust = match client.trust() {
            Ok(trust) => Some((trust, client.has_backup())),
            Err(e) => {
                warn!("trust: {e}");
                None
            }
        };
        let verification = client.verification();
        let mut reported = self.reported.lock().unwrap();
        if let Some((trust, backup)) = trust
            && reported.0 != Some((trust, backup))
        {
            reported.0 = Some((trust, backup));
            self.host.report(Update::Trust(trust, backup));
        }
        if reported.1 != verification {
            if let Some(verification) = &verification {
                self.host.report(Update::Verification(verification.clone()));
            }
            reported.1 = verification;
        }
    }

    fn exchange_keys(&self, client: &Client) {
        if (client.misses_keys() || client.has_new_keys() || client.needs_room())
            && !self.exchanging.swap(true, Ordering::Relaxed)
        {
            let _ = self.commands.send(Command::ExchangeKeys);
        }
    }

    /// Wait, but not longer than until the network comes up.
    fn pause(&self, time: Duration) {
        let (count, wake) = &self.network;
        let count = count.lock().unwrap();
        let before = *count;
        let _ = wake.wait_timeout_while(count, time, |now| *now == before);
    }
}

/// Store the texts as they come, then have them sent. Not in the task that draws: when
/// the store moves to its other half, writing takes many seconds.
fn keep_texts(shared: &Shared, texts: Receiver<Outbox>) {
    for change in texts {
        match change {
            Outbox::Keep {
                client,
                room,
                transaction,
                text,
            } => {
                if let Err(e) = client.keep_text(&room, &transaction, &text) {
                    warn!("keeping an unsent message: {e}");
                }
                let _ = shared.commands.send(Command::Deliver {
                    room,
                    transaction,
                    text,
                });
            }
            Outbox::Drop {
                client,
                room,
                transaction,
            } => client.forget_text(&room, &transaction),
        }
    }
}

fn pause_after(failures: u32, error: &Error) -> Duration {
    let pause = Duration::from_secs(1 << failures.min(5)).min(LONGEST_PAUSE);
    match error {
        Error::Server(ServerError {
            retry_after: Some(wait),
            ..
        }) => pause.max(*wait),
        _ => pause,
    }
}

/// Take in the news until this client is no longer the current one.
fn follow(shared: &Arc<Shared>, client: &Arc<Client>) {
    let mut loaded = false;
    let mut failures = 0;
    while shared.is_current(client) {
        let start = Instant::now();
        match client.sync(POLL) {
            Ok(changed) => {
                if !loaded {
                    info!(
                        "{} rooms loaded in {:.1} s",
                        client.rooms().len(),
                        start.elapsed().as_secs_f32()
                    );
                }
                if !loaded || failures > 0 {
                    shared.host.report(Update::Online(true));
                }
                failures = 0;
                if !loaded {
                    loaded = true;
                    shared.host.report(Update::Loaded);
                } else if !changed.is_empty() {
                    shared.host.report(Update::Changed);
                }
                if client.take_news() {
                    shared.host.report(Update::Message);
                }
                shared.calls.synced(client);
                shared.report_trust(client);
                shared.exchange_keys(client);
            }
            Err(e) if e.is_logged_out() => return shared.logged_out(client),
            Err(_) if !shared.is_current(client) => return,
            Err(e) => {
                warn!("sync: {e}");
                // One lost connection is nothing to worry the user with.
                if failures > 0 || !loaded {
                    shared.host.report(Update::Online(false));
                }
                shared.pause(pause_after(failures, &e));
                failures += 1;
            }
        }
    }
}

struct Worker {
    shared: Arc<Shared>,
    /// When to try again to continue the stored login.
    retry: Option<Instant>,
    failures: u32,
}

impl Worker {
    fn run(mut self, inbox: Receiver<Command>) {
        loop {
            let command = match self.retry {
                Some(at) => inbox.recv_timeout(at.saturating_duration_since(Instant::now())),
                None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match command {
                Ok(command) => self.handle(command),
                Err(RecvTimeoutError::Timeout) => self.restore(),
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// Continue with the stored login.
    fn restore(&mut self) {
        self.retry = None;
        let shared = &self.shared;
        if shared.client().is_some() {
            return;
        }
        match Client::restore(shared.host.http(), shared.kv.clone()) {
            Ok(Some(client)) => {
                self.failures = 0;
                shared.set_client(client);
            }
            Ok(None) => {}
            // Not only when the server is down: a router that is just starting
            // answers with nonsense as well.
            Err(e) => {
                warn!("continuing the login: {e}");
                shared.host.report(Update::Online(false));
                self.retry = Some(Instant::now() + pause_after(self.failures, &e));
                self.failures += 1;
            }
        }
    }

    fn handle(&mut self, command: Command) {
        let host = self.shared.host.clone();
        let client = match command {
            Command::NetworkIsUp => return self.restore(),
            Command::Login {
                server,
                user,
                password,
            } => return self.login(&server, &user, &password),
            // The server has not answered since the start, and maybe never will again.
            Command::Logout if self.shared.client().is_none() => {
                self.retry = None;
                if let Err(e) = self.shared.kv.wipe() {
                    warn!("erasing the login: {e}");
                    let text = "Die Schlüssel wurden nicht gelöscht";
                    host.report(Update::Failed(text.into()));
                }
                return host.report(Update::LoggedOut(None));
            }
            _ => self.shared.client(),
        };
        let Some(client) = client else { return };
        let (result, message) = match command {
            Command::Deliver {
                room,
                transaction,
                text,
            } => {
                // The message on the screen shows whether it worked.
                let result = client.deliver(&room, &transaction, &text);
                if let Err(e) = result {
                    warn!("sending: {e}");
                }
                (Ok(()), "")
            }
            Command::Edit(room, edit) => {
                let result = client.deliver_edit(&room, &edit);
                (result, "Bearbeiten hat nicht geklappt")
            }
            Command::Delete {
                room,
                event_id,
                transaction,
            } => {
                let result = client.deliver_deletion(&room, &event_id, &transaction);
                (result, "Löschen hat nicht geklappt")
            }
            Command::Older(room) => {
                let result = client.load_older(&room);
                host.report(Update::Older(room));
                let message = "Ältere Nachrichten wurden nicht geladen";
                (result.map(|_| ()), message)
            }
            Command::MarkRead(room) => {
                if let Err(e) = client.mark_read(&room) {
                    warn!("read marker: {e}");
                }
                (Ok(()), "")
            }
            Command::Join(room) => (client.join(&room), "Beitreten hat nicht geklappt"),
            Command::Leave(room) => (client.leave(&room), "Verlassen hat nicht geklappt"),
            Command::RequestVerification => {
                let result = client.request_verification();
                self.shared.report_trust(&client);
                if result.is_err() {
                    host.report(Update::Verification(Verification::Stopped));
                }
                (result, "Die Anfrage hat nicht geklappt")
            }
            Command::AcceptVerification => {
                let result = client.accept_verification();
                self.shared.report_trust(&client);
                (result, "Annehmen hat nicht geklappt")
            }
            Command::FinishVerification(same) => {
                let result = client.finish_verification(same);
                self.shared.report_trust(&client);
                (result, "Bestätigen hat nicht geklappt")
            }
            Command::CloseVerification => {
                if let Err(e) = client.close_verification() {
                    warn!("ending the verification: {e}");
                }
                self.shared.report_trust(&client);
                (Ok(()), "")
            }
            Command::Recover(key) => {
                let result = client.recover(&key).map_err(|e| {
                    warn!("recovery: {e}");
                    error_text(&e)
                });
                self.shared.report_trust(&client);
                host.report(Update::Recovered(result));
                self.shared.exchange_keys(&client);
                (Ok(()), "")
            }
            Command::Search(text) => {
                let found = find_people(&client, &text).map_err(|e| {
                    warn!("search: {e}");
                    error_text(&e)
                });
                host.report(Update::People(found));
                (Ok(()), "")
            }
            Command::StartChat(user) => {
                let started = UserId::parse(&*user).ok().map(|u| client.start_chat(&u));
                match started {
                    Some(Ok(room)) => host.report(Update::ChatStarted(room)),
                    Some(Err(e)) => {
                        warn!("new chat: {e}");
                        host.report(Update::People(Err(error_text(&e))));
                    }
                    None => {
                        let reason = "Das ist keine Matrix-Adresse";
                        host.report(Update::People(Err(reason.into())));
                    }
                }
                (Ok(()), "")
            }
            Command::ExchangeKeys => {
                self.shared.exchanging.store(false, Ordering::Relaxed);
                let found = client.fetch_missing_keys();
                match found.and_then(|_| client.back_up_keys()) {
                    // Whatever is left has to wait for the other commands.
                    Ok(()) => self.shared.exchange_keys(&client),
                    Err(e) => warn!("backup of the message keys: {e}"),
                }
                if client.needs_room()
                    && let Err(e) = client.make_room()
                {
                    warn!("making room for message keys: {e}");
                }
                if client.unsaved_keys() > 0 && !self.shared.told_full.swap(true, Ordering::Relaxed)
                {
                    warn!("{} message keys are not stored", client.unsaved_keys());
                    let text = "Speicher voll. Mit einer Sicherung der Schlüssel wird Platz frei.";
                    host.report(Update::Failed(text.into()));
                }
                (Ok(()), "")
            }
            Command::Decline(call) => (call.decline(&client), "Ablehnen hat nicht geklappt"),
            Command::Logout => {
                self.shared.calls.close();
                *self.shared.client.lock().unwrap() = None;
                let result = client.logout();
                host.report(Update::LoggedOut(None));
                (result, "Die Schlüssel wurden nicht gelöscht")
            }
            Command::NetworkIsUp | Command::Login { .. } => unreachable!("handled above"),
        };
        if let Err(e) = result {
            warn!("{message}: {e}");
            let reason = error_text(&e);
            host.report(Update::Failed(format!("{message}: {reason}")));
        }
        host.report(Update::Changed);
    }

    fn login(&mut self, server: &str, user: &str, password: &str) {
        self.retry = None;
        let shared = &self.shared;
        // "@anna:example.org" says everything.
        let server = if server.trim().is_empty() {
            user
        } else {
            server
        };
        let start = Instant::now();
        let client = Client::login(
            shared.host.http(),
            shared.kv.clone(),
            server,
            user,
            password,
            &shared.device_name,
        );
        match client {
            Ok(client) => {
                info!("login took {:.1} s", start.elapsed().as_secs_f32());
                shared.set_client(client);
            }
            Err(e) => {
                // Neither the name nor the password is in there.
                warn!("login: {e}");
                let reason = match &e {
                    Error::Server(e) if e.code == "M_FORBIDDEN" => {
                        "Benutzername oder Passwort ist falsch".into()
                    }
                    e => error_text(e),
                };
                shared.host.report(Update::LoginFailed(reason));
            }
        }
    }
}

/// User ID and name. A complete ID is always found.
fn find_people(client: &Client, text: &str) -> Result<Vec<(String, String)>, Error> {
    let text = text.trim();
    let mut people = Vec::new();
    if text.starts_with('@')
        && let Ok(user) = UserId::parse(text)
    {
        let name = client.name_of(&user).ok().flatten();
        people.push((user.to_string(), name.unwrap_or_else(|| user.to_string())));
    }
    for (user, name) in client.search_people(text)? {
        if !people.iter().any(|(known, _)| *known == user.as_str()) {
            let name = name.unwrap_or_else(|| user.to_string());
            people.push((user.to_string(), name));
        }
    }
    Ok(people)
}

/// For the user. The log has the details.
pub(crate) fn error_text(error: &Error) -> String {
    match error {
        Error::Offline(e) if e.starts_with(CERTIFICATE) => {
            "Das Zertifikat des Servers ist ungültig".into()
        }
        Error::Offline(_) => "Der Server ist nicht erreichbar".into(),
        Error::Protocol(_) => "Unter dieser Adresse ist kein Matrix-Server".into(),
        Error::NoPasswordLogin => "Dieser Server erlaubt keine Anmeldung mit Passwort".into(),
        Error::NoRecovery => "Dein Konto hat keinen Wiederherstellungsschlüssel".into(),
        Error::WrongRecoveryKey => "Dieser Schlüssel ist nicht richtig".into(),
        Error::Internal(_) => "Interner Fehler".into(),
        Error::Server(e) => match (&*e.code, e.retry_after) {
            (_, Some(wait)) => format!(
                "Zu viele Versuche. Bitte {} Sekunden warten.",
                wait.as_secs().max(1)
            ),
            ("M_FORBIDDEN", _) => "Der Server erlaubt das nicht".into(),
            ("M_USER_DEACTIVATED", _) => "Dieses Konto ist deaktiviert".into(),
            ("M_LIMIT_EXCEEDED", _) => "Zu viele Versuche. Bitte später noch einmal.".into(),
            ("", _) => format!("Der Server antwortet mit Fehler {}", e.status),
            _ => format!("Der Server meldet: {}", e.message),
        },
    }
}
