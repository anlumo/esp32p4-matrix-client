//! Fills the screens from the client and passes on what the user does. Belongs to
//! the task that draws.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use log::info;
use p4m_client::client::{Client, RoomInfo};
use p4m_client::room::{Body, Message, Room, SendState};
use p4m_client::trust::{Trust, Verification};
use p4m_core::quiet::Cause;
use p4m_core::sleep::Sleep;
use p4m_core::{clock, sas};
use p4m_ui::slint::{Color, ComponentHandle, Model, ModelRc, SharedString, Timer, VecModel, Weak};
use p4m_ui::{
    App, AutoSleep, Call, CallStep, Chat, DoNotDisturb, Login, MessageRow, Nav, Page, People,
    Person, Picture, RoomRow, TrustLevel, Verify, VerifyStep, Viewer,
};
use ruma::{OwnedRoomId, RoomId};

use crate::call_ui::CallUi;
use crate::calls::Phase;
use crate::matrix::{Matrix, Update};
use crate::picture_ui::PictureUi;

/// A room with fewer messages than this loads older ones when it is opened.
const ENOUGH: usize = 15;
const FAILURE_TIME: Duration = Duration::from_secs(6);
/// Dark enough for white letters.
const DISCS: [(u8, u8, u8); 8] = [
    (0x36, 0x8b, 0xd6),
    (0xac, 0x3b, 0xa8),
    (0x03, 0x8a, 0x68),
    (0xc7, 0x3e, 0x70),
    (0xb5, 0x5b, 0x1c),
    (0x2d, 0x7d, 0x9a),
    (0x5c, 0x56, 0xf5),
    (0x5f, 0x82, 0x1f),
];

pub struct Ui {
    app: Weak<App>,
    matrix: Matrix,
    rooms: Rc<VecModel<RoomRow>>,
    messages: Rc<VecModel<MessageRow>>,
    open: RefCell<Option<OwnedRoomId>>,
    /// A chat that was just started and comes with the next news.
    expected: RefCell<Option<OwnedRoomId>>,
    loading_older: Cell<bool>,
    /// The newest message when the room was last marked as read.
    read: RefCell<String>,
    failure: Timer,
    call: Rc<CallUi>,
    pictures: Rc<PictureUi>,
    sleep: Cell<Sleep>,
    start: Instant,
}

impl Ui {
    /// `show_wifi` opens the WiFi setup.
    pub fn new(app: &App, matrix: Matrix, show_wifi: impl Fn() + 'static) -> Rc<Self> {
        let ui = Rc::new(Self {
            app: app.as_weak(),
            call: CallUi::new(app, matrix.clone()),
            pictures: PictureUi::new(app, matrix.clone()),
            matrix,
            rooms: Default::default(),
            messages: Default::default(),
            open: Default::default(),
            expected: Default::default(),
            loading_older: Default::default(),
            read: Default::default(),
            failure: Default::default(),
            sleep: Default::default(),
            start: Instant::now(),
        });
        app.global::<Nav>().on_show_wifi(show_wifi);

        let to = ui.clone();
        app.global::<Login>()
            .on_login(move |server, user, password| {
                to.matrix.login(server.into(), user.into(), password.into())
            });

        let chat = app.global::<Chat>();
        chat.set_rooms(ModelRc::from(ui.rooms.clone()));
        chat.set_messages(ModelRc::from(ui.messages.clone()));
        let to = ui.clone();
        chat.on_open(move |room| to.open_room(RoomId::parse(&*room).ok()));
        let to = ui.clone();
        chat.on_send(move |text| {
            let text = text.trim();
            if let Some(room) = &*to.open.borrow()
                && !text.is_empty()
            {
                to.matrix.send_text(room, text.into());
            }
            to.show_room();
        });
        let to = ui.clone();
        chat.on_retry(move |transaction| {
            if let Some(room) = &*to.open.borrow() {
                to.matrix.retry(room, &transaction);
            }
            to.show_room();
        });
        let to = ui.clone();
        chat.on_remove(move |transaction| {
            if let Some(room) = &*to.open.borrow() {
                to.matrix.drop_unsent(room, &transaction);
            }
            to.show_room();
        });
        ui.connect_changes(&chat);
        let to = ui.clone();
        chat.on_older(move || to.load_older());
        let to = ui.clone();
        chat.on_join(move || {
            if let Some(room) = &*to.open.borrow() {
                to.matrix.join(room);
            }
        });
        let to = ui.clone();
        chat.on_leave(move || {
            if let Some(room) = &*to.open.borrow() {
                to.matrix.leave(room);
            }
        });
        let to = ui.clone();
        chat.on_logout(move || {
            to.app().global::<Login>().set_busy(false);
            to.matrix.logout();
        });
        let to = ui.clone();
        app.global::<Call>().on_start(move |camera| {
            if let Some(room) = &*to.open.borrow() {
                to.matrix.call(room, camera);
            }
        });
        ui.connect_verify(app);
        ui.connect_people(app);
        ui.connect_pictures(app);
        ui
    }

    /// Editing and deleting our own messages.
    fn connect_changes(self: &Rc<Self>, chat: &Chat) {
        let to = self.clone();
        chat.on_text_of(move |id| to.text_of(&id).unwrap_or_default().into());
        let to = self.clone();
        chat.on_save(move |id, text| {
            let text = text.trim();
            let Some(room) = to.open.borrow().clone() else {
                return false;
            };
            if text.is_empty() {
                return false;
            }
            let is_same = to.text_of(&id).is_some_and(|old| old.trim() == text);
            let is_saved = is_same || to.matrix.edit(&room, &id, text);
            if !is_saved {
                let reason = "Diese Nachricht lässt sich nicht mehr bearbeiten";
                to.update(Update::Failed(reason.into()));
            }
            to.show_room();
            is_saved
        });
        let to = self.clone();
        chat.on_delete(move |id| {
            if let Some(room) = &*to.open.borrow() {
                to.matrix.delete(room, &id);
            }
            to.show_room();
        });
    }

    /// The text of a message in the open room.
    fn text_of(&self, event_id: &str) -> Option<String> {
        let room = self.open.borrow().clone()?;
        let text = self.matrix.client()?.with_room(&room, |room| {
            let message = room.messages().iter().find(|m| m.id == event_id)?;
            message.text().map(String::from)
        });
        text.flatten()
    }

    fn connect_verify(self: &Rc<Self>, app: &App) {
        let page = app.global::<Verify>();
        let to = self.clone();
        page.on_open(move || {
            let app = to.app();
            let page = app.global::<Verify>();
            page.set_agreed(false);
            page.set_key("".into());
            page.set_step(VerifyStep::Choose);
            app.global::<Nav>().set_page(Page::Verify);
        });
        let to = self.clone();
        page.on_ask_device(move || {
            to.app().global::<Verify>().set_step(VerifyStep::Waiting);
            to.matrix.request_verification();
        });
        let to = self.clone();
        page.on_accept(move || {
            to.app().global::<Verify>().set_step(VerifyStep::Waiting);
            to.matrix.accept_verification();
        });
        let to = self.clone();
        page.on_finish(move |same| to.matrix.finish_verification(same));
        let to = self.clone();
        page.on_recover(move |key| {
            to.app().global::<Verify>().set_step(VerifyStep::Opening);
            to.matrix.recover(key.into());
        });
        let to = self.clone();
        page.on_close(move || {
            to.app().global::<Verify>().set_key("".into());
            to.matrix.close_verification();
            to.app().global::<Nav>().set_page(Page::Chats);
        });
    }

    fn connect_people(self: &Rc<Self>, app: &App) {
        let page = app.global::<People>();
        let to = self.clone();
        page.on_open(move || {
            let app = to.app();
            let page = app.global::<People>();
            page.set_busy(false);
            page.set_hint("".into());
            page.set_found(ModelRc::default());
            app.global::<Nav>().set_page(Page::People);
        });
        let to = self.clone();
        page.on_search(move |text| to.matrix.search(text.into()));
        let to = self.clone();
        page.on_start(move |user| to.matrix.start_chat(user.into()));
    }

    fn connect_pictures(self: &Rc<Self>, app: &App) {
        let to = self.clone();
        app.global::<Chat>().on_picture_seen(move |key| {
            if let Some(room) = &*to.open.borrow() {
                to.pictures.seen(room, &key);
            }
            to.show_room();
        });
        let to = self.clone();
        app.global::<Viewer>().on_open(move |key| {
            if let Some(room) = &*to.open.borrow() {
                to.pictures.open(room, &key);
            }
            to.show_room();
        });
    }

    fn show_verification(&self, app: &App, verification: Verification) {
        let page = app.global::<Verify>();
        page.set_step(match verification {
            Verification::Asked => {
                page.set_agreed(false);
                // Not over the login or the WiFi setup.
                let nav = app.global::<Nav>();
                if nav.get_page() == Page::Chats {
                    nav.set_page(Page::Verify);
                }
                VerifyStep::Asked
            }
            Verification::Waiting => VerifyStep::Waiting,
            Verification::Compare(numbers) => {
                let pictures = numbers.map(|n| {
                    let (emoji, name) = sas::PICTURES[usize::from(n) % sas::PICTURES.len()];
                    Picture {
                        emoji: emoji.into(),
                        name: name.into(),
                    }
                });
                page.set_pictures(ModelRc::new(VecModel::from(pictures.to_vec())));
                VerifyStep::Compare
            }
            Verification::Done => VerifyStep::Done,
            Verification::Stopped => VerifyStep::Stopped,
        });
    }

    fn app(&self) -> App {
        self.app.upgrade().expect("the screens live forever")
    }

    /// Leave the WiFi setup: to the chats, or to the login if there is none.
    pub fn proceed(&self) {
        let page = if self.matrix.has_login() {
            Page::Chats
        } else {
            Page::Login
        };
        self.app().global::<Nav>().set_page(page);
    }

    /// Whether the display is to be dark. It then draws nothing.
    pub fn is_asleep(&self) -> bool {
        self.sleep.get().is_asleep()
    }

    /// The button for the sleep.
    pub fn press_button(&self) {
        let mut sleep = self.sleep.get();
        sleep.press(self.in_call(), self.start.elapsed());
        self.sleep.set(sleep);
        self.catch_up();
    }

    /// A finger is on the glass, or not any more. Returns whether the screen may know.
    pub fn touch(&self, down: bool) -> bool {
        let mut sleep = self.sleep.get();
        let counts = sleep.touch(down, self.start.elapsed());
        let wakes = self.is_asleep() && !sleep.is_asleep();
        self.sleep.set(sleep);
        if wakes {
            info!("a touch ends the sleep");
            self.catch_up();
        }
        counts
    }

    /// There is a call on the screen, or it rings.
    fn in_call(&self) -> bool {
        let step = self.app().global::<Call>().get_step();
        !matches!(step, CallStep::None | CallStep::Over)
    }

    /// To be called all the time: it falls asleep when nobody has used it for as long as
    /// the menu says. `in_use`: somebody does so now.
    pub fn idle(&self, in_use: bool, now: Instant) {
        let now = now - self.start;
        let mut sleep = self.sleep.get();
        if in_use || self.in_call() {
            sleep.keep_awake(now);
        } else {
            let minutes = self.app().global::<AutoSleep>().get_minutes() as u64;
            let limit = (minutes > 0).then(|| Duration::from_secs(60 * minutes));
            if sleep.idle(limit, now) {
                info!("nobody has used it for {minutes} min");
            }
        }
        self.sleep.set(sleep);
    }

    fn wake(&self, cause: Cause) {
        let quiet = self.app().global::<DoNotDisturb>().get_on();
        let mut sleep = self.sleep.get();
        let wakes = sleep.wake(cause, quiet, self.start.elapsed());
        self.sleep.set(sleep);
        if wakes {
            info!("{cause:?} ends the sleep");
            self.catch_up();
        }
    }

    /// While it sleeps, nobody needs the rows of the chats.
    fn catch_up(&self) {
        if !self.is_asleep() {
            self.show_all();
        }
    }

    pub fn update(&self, update: Update) {
        let app = self.app();
        let (nav, login, chat) = (
            app.global::<Nav>(),
            app.global::<Login>(),
            app.global::<Chat>(),
        );
        match update {
            Update::LoginFailed(reason) => {
                login.set_busy(false);
                login.set_error(reason.into());
            }
            Update::LoggedIn => {
                if let Some(client) = self.matrix.client() {
                    chat.set_account(client.user().as_str().into());
                    chat.set_device(client.device().into());
                }
                login.set_busy(false);
                if nav.get_page() == Page::Login {
                    nav.set_page(Page::Chats);
                }
            }
            Update::Loaded => {
                chat.set_loaded(true);
                self.show_all();
            }
            Update::Changed => self.catch_up(),
            Update::Message => self.wake(Cause::Message),
            Update::Online(online) => chat.set_online(online),
            Update::Older(room) => {
                if self.open.borrow().as_ref() == Some(&room) {
                    chat.set_grows_upwards(true);
                    self.loading_older.set(false);
                    self.show_room();
                }
            }
            Update::Failed(what) => {
                chat.set_failure(what.into());
                let app = self.app.clone();
                self.failure.start(
                    p4m_ui::slint::TimerMode::SingleShot,
                    FAILURE_TIME,
                    move || {
                        if let Some(app) = app.upgrade() {
                            app.global::<Chat>().set_failure("".into());
                        }
                    },
                );
            }
            Update::Trust(trust, backup) => {
                let page = app.global::<Verify>();
                page.set_trust(match trust {
                    Trust::NoIdentity => TrustLevel::NoIdentity,
                    Trust::Unverified => TrustLevel::Unverified,
                    Trust::Verified => TrustLevel::Verified,
                });
                page.set_backup(backup);
            }
            Update::Verification(verification) => self.show_verification(&app, verification),
            Update::Recovered(result) => {
                let page = app.global::<Verify>();
                match result {
                    Ok(()) => {
                        page.set_key("".into());
                        page.set_step(VerifyStep::Done);
                    }
                    Err(reason) => {
                        page.set_error(reason.into());
                        page.set_step(VerifyStep::Key);
                    }
                }
            }
            Update::People(found) => {
                let page = app.global::<People>();
                page.set_busy(false);
                let found = found.unwrap_or_else(|reason| {
                    page.set_hint(reason.into());
                    Vec::new()
                });
                if !found.is_empty() {
                    page.set_hint("".into());
                } else if page.get_hint().is_empty() {
                    let hint = "Niemand gefunden. Die vollständige Adresse \
                                (@name:server) geht immer.";
                    page.set_hint(hint.into());
                }
                let rows = found.into_iter().map(|(user, name)| Person {
                    user: user.into(),
                    name: name.into(),
                });
                page.set_found(ModelRc::new(VecModel::from(rows.collect::<Vec<_>>())));
            }
            Update::ChatStarted(room) => {
                app.global::<People>().set_busy(false);
                if nav.get_page() == Page::People {
                    nav.set_page(Page::Chats);
                    *self.expected.borrow_mut() = Some(room);
                    self.show_all();
                }
            }
            Update::Picture {
                key,
                large,
                picture,
            } => {
                self.pictures.loaded(&key, large, picture);
                if !large {
                    self.show_room();
                }
            }
            Update::Call(view) => {
                match view.as_ref().map(|view| &view.phase) {
                    None | Some(Phase::Over(_)) => {}
                    Some(Phase::Incoming) => self.wake(Cause::IncomingCall),
                    Some(_) => self.wake(Cause::JoinedCall),
                }
                self.call.update(view);
                self.show_room();
            }
            Update::LoggedOut(reason) => {
                app.global::<Verify>().set_trust(TrustLevel::Unknown);
                chat.set_loaded(false);
                chat.set_online(true);
                self.open_room(None);
                self.pictures.clear();
                self.rooms.set_vec(Vec::new());
                login.set_busy(false);
                login.set_error(reason.unwrap_or_default().into());
                if nav.get_page() != Page::Wifi {
                    nav.set_page(Page::Login);
                }
            }
        }
    }

    fn show_all(&self) {
        let Some(client) = self.matrix.client() else {
            return;
        };
        let now = now_ms();
        let own = client.user().as_str();
        let mut rooms = client.rooms();
        let page = self.app().global::<Nav>().get_page();
        for room in &mut rooms {
            // Being read right now; the server only confirms it a moment later.
            if page == Page::Chats && self.open.borrow().as_ref() == Some(&room.id) {
                room.unread = 0;
            }
        }
        let rows = rooms.iter().map(|room| room_row(room, own, now)).collect();
        replace(&self.rooms, rows);
        let expected = self.expected.borrow().clone();
        if let Some(room) = expected
            && client.with_room(&room, |_| ()).is_some()
        {
            self.expected.borrow_mut().take();
            self.open_room(Some(room));
        }
        self.show_room();
    }

    fn open_room(&self, room: Option<OwnedRoomId>) {
        let app = self.app();
        let chat = app.global::<Chat>();
        chat.set_room(room.as_ref().map_or("", |r| r.as_str()).into());
        *self.open.borrow_mut() = room;
        self.loading_older.set(false);
        self.read.borrow_mut().clear();
        self.pictures.leave_room();
        self.messages.set_vec(Vec::new());
        self.show_room();
        if self.messages.row_count() < ENOUGH && chat.get_has_older() {
            self.load_older();
        }
    }

    fn load_older(&self) {
        if let Some(room) = &*self.open.borrow()
            && !self.loading_older.replace(true)
        {
            self.app().global::<Chat>().set_loading_older(true);
            self.matrix.load_older(room);
        }
    }

    /// Bring the open room up to date.
    fn show_room(&self) {
        let Some(id) = self.open.borrow().clone() else {
            return;
        };
        let app = self.app();
        let chat = app.global::<Chat>();
        let client = self.matrix.client();
        let found = client.as_ref().and_then(|client| {
            client.with_room(&id, |room| {
                chat.set_title(room_name(room.display_name(client.user().as_str())).into());
                chat.set_encrypted(room.encryption.is_some());
                chat.set_invited(room.invited);
                chat.set_has_older(room.older.is_some());
                chat.set_loading_older(self.loading_older.get());
                replace(&self.messages, self.message_rows(client, room, now_ms()));
                chat.set_grows_upwards(false);
                let callers = p4m_rtc::member::members(room, now_ms());
                app.global::<Call>().set_in_room(callers.len() as i32);
                self.unread(room)
            })
        });
        match found {
            Some(true) => self.matrix.mark_read(&id),
            Some(false) => {}
            // Left, here or on another device.
            None => self.open_room(None),
        }
    }

    /// Whether the user sees messages that the server does not know as read.
    fn unread(&self, room: &Room) -> bool {
        if self.is_asleep() || self.app().global::<Nav>().get_page() != Page::Chats {
            return false;
        }
        let newest = room.messages().last().map_or("", |m| &m.id);
        room.unread > 0 && self.read.replace(newest.into()) != newest
    }

    fn message_rows(&self, client: &Client, room: &Room, now: u64) -> Vec<MessageRow> {
        let own = client.user().as_str();
        let mut before: Option<&Message> = None;
        let mut rows = Vec::with_capacity(room.messages().len());
        for message in room.messages() {
            rows.push(self.message_row(own, room, before, message, now));
            before = Some(message);
        }
        rows
    }

    fn message_row(
        &self,
        own: &str,
        room: &Room,
        before: Option<&Message>,
        message: &Message,
        now: u64,
    ) -> MessageRow {
        let new_day = before.is_none_or(|b| !clock::same_day(b.time, message.time));
        let is_own = message.sender == own;
        let sender = room.member_name(&message.sender);
        let same_sender = before.is_some_and(|b| b.sender == message.sender);
        let change = message.change.as_ref();
        let failed_edit = change.filter(|c| c.failed);
        let can_change = is_own && message.state == SendState::Sent && change.is_none();
        MessageRow {
            id: if can_change {
                message.id.as_str().into()
            } else {
                SharedString::new()
            },
            editable: message.text().is_some(),
            transaction: match (message.state, failed_edit) {
                (SendState::Failed, _) => message.transaction.as_deref().unwrap_or("").into(),
                (_, Some(edit)) => edit.transaction.as_str().into(),
                _ => SharedString::new(),
            },
            day: if new_day {
                clock::day_text(message.time, now).into()
            } else {
                SharedString::new()
            },
            sender: if is_own || same_sender && !new_day {
                SharedString::new()
            } else {
                sender.into()
            },
            text: match message.shown() {
                Body::Image(image) => image.caption.as_deref().unwrap_or("").into(),
                body => body_text(body, sender).into(),
            },
            picture: self.pictures.row(message),
            note: note(message).into(),
            own: is_own,
            quiet: !matches!(
                message.body,
                Body::Text(_) | Body::Emote(_) | Body::Image(_)
            ),
            failed: message.state == SendState::Failed || failed_edit.is_some(),
            failed_edit: failed_edit.is_some(),
        }
    }
}

/// Below a message: when it was, and what is going on with it.
fn note(message: &Message) -> String {
    let time = clock::time_text(message.time);
    match (message.state, &message.change) {
        (SendState::Sending, _) => "wird gesendet…".into(),
        (SendState::Failed, _) => format!("nicht gesendet · {time}"),
        (_, Some(change)) if change.failed => format!("Änderung nicht gesendet · {time}"),
        (_, Some(change)) if change.body.is_some() => "wird geändert…".into(),
        (_, Some(_)) => "wird gelöscht…".into(),
        _ if message.edited => format!("bearbeitet · {time}"),
        _ => time,
    }
}

fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_millis() as u64)
}

/// Change only the rows that are different: drawing is what takes the time.
fn replace<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    let old = model.row_count();
    let same = |a: usize, b: usize| model.row_data(a).as_ref() == Some(&rows[b]);
    let shorter = old.min(rows.len());
    let front = (0..shorter).take_while(|&i| same(i, i)).count();
    let back = (0..shorter - front)
        .take_while(|&i| same(old - 1 - i, rows.len() - 1 - i))
        .count();
    let (old_end, new_end) = (old - back, rows.len() - back);
    let common = (old_end - front).min(new_end - front);
    for i in front..front + common {
        model.set_row_data(i, rows[i].clone());
    }
    for _ in front + common..old_end {
        model.remove(front + common);
    }
    for (i, row) in rows[..new_end].iter().enumerate().skip(front + common) {
        model.insert(i, row.clone());
    }
}

pub(crate) fn room_name(name: Option<String>) -> String {
    name.unwrap_or_else(|| "Leerer Chat".into())
}

/// First letters of the first two words.
pub(crate) fn initials(name: &str) -> String {
    let letters = name
        .split_whitespace()
        .filter_map(|word| word.chars().find(|c| c.is_alphanumeric()));
    letters.take(2).flat_map(char::to_uppercase).collect()
}

pub(crate) fn disc(id: &str) -> Color {
    let sum = id
        .bytes()
        .fold(0_u32, |sum, b| sum.wrapping_mul(31).wrapping_add(b.into()));
    let (r, g, b) = DISCS[sum as usize % DISCS.len()];
    Color::from_rgb_u8(r, g, b)
}

fn body_text(body: &Body, sender: &str) -> String {
    match body {
        Body::Text(text) | Body::Notice(text) => text.clone(),
        Body::Emote(text) => format!("* {sender} {text}"),
        Body::Image(image) => match &image.caption {
            Some(caption) => format!("Bild: {caption}"),
            None => format!("Bild: {}", image.name),
        },
        Body::Attachment { kind, name } => {
            let kind = match &**kind {
                "m.image" => "Bild",
                "m.video" => "Video",
                "m.audio" => "Audio",
                "m.location" => "Standort",
                _ => "Datei",
            };
            format!("{kind}: {name}")
        }
        Body::Undecryptable => "Diese Nachricht kann hier nicht entschlüsselt werden".into(),
    }
}

fn room_row(room: &RoomInfo, own: &str, now: u64) -> RoomRow {
    let name = room_name(room.name.clone());
    let preview = room.last.as_ref().map_or(String::new(), |message| {
        let text = body_text(message.shown(), &message.sender);
        // One line, and not the whole novel.
        let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let text: String = text.chars().take(80).collect();
        if message.sender == own {
            format!("Du: {text}")
        } else {
            text
        }
    });
    let time = room.last.as_ref().map(|m| clock::short_text(m.time, now));
    RoomRow {
        id: room.id.as_str().into(),
        initials: initials(&name).into(),
        disc: disc(room.id.as_str()),
        name: name.into(),
        preview: preview.into(),
        time: time.unwrap_or_default().into(),
        unread: room.unread.min(1000) as i32,
        invited: room.invited,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_end_up_equal_to_the_new_rows() {
        let cases: [(&[i32], &[i32]); 9] = [
            (&[], &[1, 2]),
            (&[1, 2], &[]),
            (&[1, 2], &[1, 2, 3]),
            (&[3, 4], &[1, 2, 3, 4]),
            (&[1, 2, 3], &[1, 9, 3]),
            (&[1, 2, 3], &[3]),
            (&[1, 1, 1], &[1, 1]),
            (&[1, 2, 3, 4], &[2, 1, 4, 3, 5]),
            (&[1, 5, 9], &[1, 2, 3, 4, 9]),
        ];
        for (old, new) in cases {
            let model = VecModel::from(old.to_vec());
            replace(&model, new.to_vec());
            assert_eq!(model.iter().collect::<Vec<_>>(), new, "from {old:?}");
        }
    }

    #[test]
    fn initials_of_all_kinds_of_names() {
        assert_eq!(initials("Anna Berger"), "AB");
        assert_eq!(initials("@ben:example.org"), "B");
        assert_eq!(initials("übung (alt) neu"), "ÜA");
        assert_eq!(initials("🎉"), "");
    }
}
