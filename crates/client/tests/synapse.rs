//! Two clients talk to each other over the local test server.
//!
//!   ../testserver/up.sh
//!   cargo test -p p4m-client --features pc --test synapse -- --ignored

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use p4m_client::api::{Error, Http};
use p4m_client::client::Client;
use p4m_client::pc::http;
use p4m_client::room::{Body, SendState};
use p4m_client::trust::{Trust, Verification};
use p4m_core::kv::{Kv, MemoryFlash};
use ruma::api::client::backup::{delete_backup_version, get_latest_backup_info};
use ruma::api::client::membership::invite_user;
use ruma::api::client::room::create_room;
use ruma::api::client::state::send_state_event;
use ruma::events::EmptyStateKey;
use ruma::events::room::encryption::RoomEncryptionEventContent;
use ruma::{OwnedRoomId, RoomId};

const NO_WAIT: Duration = Duration::ZERO;

/// Sync until something is the case. The server needs a moment for every change.
fn sync_until(client: &Client, what: &str, done: impl Fn(&Client) -> bool) {
    let start = std::time::Instant::now();
    while !done(client) {
        assert!(start.elapsed() < Duration::from_secs(10), "no {what}");
        client.sync(Duration::from_millis(500)).unwrap();
    }
}

fn sync_until_texts(client: &Client, room: &RoomId, expected: &[&str]) {
    sync_until(client, &format!("{expected:?}"), |c| {
        texts(c, room) == expected
    });
}

fn server_data(file: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testserver/data");
    std::fs::read_to_string(path.join(file)).expect("start testserver/up.sh first")
}

fn server() -> String {
    let env = server_data("env");
    let host = env
        .lines()
        .find_map(|l| l.strip_prefix("HOST_IP="))
        .unwrap();
    format!("http://{host}:18008")
}

fn store(flash: &MemoryFlash) -> Arc<Kv> {
    Arc::new(Kv::open(Box::new(flash.clone())).unwrap())
}

fn login(user: &str) -> (Client, MemoryFlash) {
    let accounts = server_data("accounts");
    let mut words = accounts.lines().filter_map(|l| l.split_once(' '));
    let password = words.find(|(name, _)| *name == user).unwrap().1;
    login_with(user, password)
}

/// A new account without an identity; the name is the password too.
fn new_account(name: &str) -> String {
    let millis = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis();
    let name = format!("{name}{millis}");
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testserver");
    let register = std::process::Command::new("docker")
        .current_dir(dir)
        .args(["compose", "--env-file", "data/env", "exec", "-T", "synapse"])
        .args(["register_new_matrix_user", "-u", &name, "-p", &name])
        .args(["--no-admin", "-c", "/data/homeserver.yaml"])
        .arg("http://localhost:8008")
        .output()
        .unwrap();
    assert!(register.status.success(), "{register:?}");
    name
}

fn login_with(user: &str, password: &str) -> (Client, MemoryFlash) {
    let flash = MemoryFlash::new(8 << 20);
    let client = Client::login(http(), store(&flash), &server(), user, password, "p4m test");
    let client = client.unwrap();
    client.sync(NO_WAIT).unwrap();
    (client, flash)
}

/// A room of `host` that `guest` has joined.
fn room(host: &Client, guest: &Client, encrypted: bool) -> OwnedRoomId {
    let id = host
        .api()
        .call(create_room::v3::Request::new())
        .unwrap()
        .room_id;
    if encrypted {
        let content = RoomEncryptionEventContent::with_recommended_defaults();
        let request = send_state_event::v3::Request::new(id.clone(), &EmptyStateKey, &content);
        host.api().call(request.unwrap()).unwrap();
    }
    let guest_id = invite_user::v3::InvitationRecipient::UserId(
        invite_user::v3::InviteUserId::new(guest.user().to_owned()),
    );
    let invitation = invite_user::v3::Request::new(id.clone(), guest_id);
    host.api().call(invitation).unwrap();
    sync_until(guest, "invitation", |c| {
        c.with_room(&id, |r| r.invited) == Some(true)
    });
    guest.join(&id).unwrap();
    sync_until(guest, "joined room", |c| {
        c.with_room(&id, |r| r.invited) == Some(false)
    });
    sync_until(host, "guest", |c| {
        let user = guest.user().as_str();
        let joined = c.with_room(&id, |r| {
            r.encryption.is_some() == encrypted && r.recipients().any(|u| u == user)
        });
        joined == Some(true)
    });
    id
}

fn texts(client: &Client, room: &RoomId) -> Vec<String> {
    let texts = client.with_room(room, |room| {
        let bodies = room.messages().iter().map(|m| match &m.body {
            Body::Text(text) => text.clone(),
            other => format!("{other:?}"),
        });
        bodies.collect()
    });
    texts.unwrap()
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn a_wrong_password_is_reported() {
    let kv = store(&MemoryFlash::new(8 << 20));
    let result = Client::login(http(), kv.clone(), &server(), "anna", "wrong", "p4m test");
    match result.err().unwrap() {
        Error::Server(e) => assert_eq!((e.status, &*e.code), (403, "M_FORBIDDEN")),
        other => panic!("{other}"),
    }
    assert!(!Client::has_session(&kv));
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn an_open_room_works() {
    let (anna, _) = login("anna");
    let (ben, _) = login("ben");
    let id = room(&anna, &ben, false);
    anna.send_text(&id, "Hallo Ben").unwrap();
    sync_until_texts(&ben, &id, &["Hallo Ben"]);

    let rooms = ben.rooms();
    let line = rooms.iter().find(|r| r.id == id).unwrap();
    assert_eq!((line.unread, line.encrypted), (1, false));
    // Reading it on one device counts for the other one too.
    let (phone, _) = login("ben");
    sync_until_texts(&phone, &id, &["Hallo Ben"]);
    phone.mark_read(&id).unwrap();
    assert_eq!(phone.with_room(&id, |r| r.unread), Some(0));
    sync_until(&ben, "read room", |c| {
        c.with_room(&id, |r| r.unread) == Some(0)
    });
    phone.logout().unwrap();

    ben.leave(&id).unwrap();
    sync_until(&ben, "end", |c| c.with_room(&id, |_| ()).is_none());
    anna.logout().unwrap();
    ben.logout().unwrap();
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn older_messages_can_be_loaded() {
    let (anna, _) = login("anna");
    let (ben, flash) = login("ben");
    let id = room(&anna, &ben, false);
    let sent: Vec<String> = (0..45).map(|i| format!("message {i}")).collect();
    for text in &sent {
        anna.send_text(&id, text).unwrap();
    }
    // After a restart only the latest ones are there. The server may repeat its
    // answer to the first sync after the login; the next sync catches up.
    drop(ben);
    let ben = Client::restore(http(), store(&flash)).unwrap().unwrap();
    sync_until(&ben, "latest message", |c| {
        c.with_room(&id, |_| ()).is_some() && texts(c, &id).last() == sent.last()
    });
    assert!(texts(&ben, &id).len() <= 20);
    while ben.load_older(&id).unwrap() {}
    assert_eq!(texts(&ben, &id), sent);
    anna.logout().unwrap();
    ben.logout().unwrap();
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn an_encrypted_room_works_and_survives_a_restart() {
    let (anna, _) = login("anna");
    let (ben, flash) = login("ben");
    let id = room(&anna, &ben, true);
    anna.send_text(&id, "geheim").unwrap();
    sync_until_texts(&ben, &id, &["geheim"]);
    ben.send_text(&id, "auch geheim").unwrap();
    // Our own message is there once, although it came back with the sync.
    sync_until_texts(&anna, &id, &["geheim", "auch geheim"]);
    let state = anna.with_room(&id, |r| r.messages()[0].state);
    assert_eq!(state, Some(SendState::Sent));

    // The server never saw the text.
    let request = ruma::api::client::message::get_message_events::v3::Request::backward(id.clone());
    let stored = anna.api().call(request).unwrap().chunk;
    assert!(!stored.iter().any(|e| e.json().get().contains("geheim")));

    // Everything Ben needs is in his flash.
    drop(ben);
    let ben = Client::restore(http(), store(&flash)).unwrap().unwrap();
    sync_until(&ben, "old messages", |c| {
        c.with_room(&id, |_| ()).is_some() && texts(c, &id) == ["geheim", "auch geheim"]
    });
    anna.send_text(&id, "nach dem Neustart").unwrap();
    sync_until_texts(&ben, &id, &["geheim", "auch geheim", "nach dem Neustart"]);

    // Logging out leaves nothing behind.
    ben.logout().unwrap();
    assert!(Client::restore(http(), store(&flash)).unwrap().is_none());
    anna.logout().unwrap();
}

/// The room as the server hands it out now, newest first.
fn events(client: &Client, id: &RoomId) -> Vec<serde_json::Value> {
    let mut request =
        ruma::api::client::message::get_message_events::v3::Request::backward(id.to_owned());
    request.limit = 50_u32.into();
    let events = client.api().call(request).unwrap().chunk;
    let events = events.iter().map(|e| e.json().get());
    events.map(|e| serde_json::from_str(e).unwrap()).collect()
}

fn id_of(client: &Client, room: &RoomId, text: &str) -> String {
    let id = client.with_room(room, |r| {
        let mut messages = r.messages().iter();
        let found = messages.find(|m| m.body == Body::Text(text.into()));
        found.map(|m| m.id.clone())
    });
    id.flatten().unwrap()
}

fn edit(client: &Client, room: &RoomId, id: &str, text: &str) {
    let edit = client.prepare_edit(room, id, text).unwrap();
    client.deliver_edit(room, &edit).unwrap();
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn our_messages_can_be_edited_and_deleted() {
    let (anna, _) = login("anna");
    let (ben, flash) = login("ben");
    // Another device of Ben.
    let (phone, _) = login("ben");
    let mut rooms = Vec::new();
    for encrypted in [false, true] {
        let id = room(&anna, &ben, encrypted);
        rooms.push(id.clone());
        sync_until(&phone, "room", |c| c.with_room(&id, |_| ()).is_some());
        for text in ["eins", "zwo", "drei"] {
            ben.send_text(&id, text).unwrap();
        }
        for client in [&anna, &ben, &phone] {
            sync_until_texts(client, &id, &["eins", "zwo", "drei"]);
        }
        let changed = id_of(&ben, &id, "zwo");

        // --- Editing ---
        assert!(anna.prepare_edit(&id, &changed, "gemein").is_none());
        edit(&ben, &id, &changed, "zwei");
        assert_eq!(texts(&ben, &id), ["eins", "zwei", "drei"]);
        edit(&ben, &id, &changed, "zwei\nund mehr");
        for client in [&anna, &ben, &phone] {
            sync_until_texts(client, &id, &["eins", "zwei\nund mehr", "drei"]);
            let message = |r: &p4m_client::room::Room| r.messages()[1].clone();
            let message = client.with_room(&id, message).unwrap();
            assert_eq!((message.edited, &message.change), (true, &None));
        }
        // The message of another device.
        edit(&phone, &id, &id_of(&phone, &id, "drei"), "dreizehn");
        for client in [&anna, &ben] {
            sync_until_texts(client, &id, &["eins", "zwei\nund mehr", "dreizehn"]);
        }

        // --- Deleting: the text is in the message and in its edits ---
        let stored = events(&anna, &id);
        let edits = |events: &[serde_json::Value]| {
            let targets = events.iter();
            let targets = targets.map(|e| &e["content"]["m.relates_to"]["event_id"]);
            targets.filter(|id| **id == *changed).count()
        };
        assert_eq!(edits(&stored), 2);
        assert!(anna.prepare_deletion(&id, &changed).is_none());
        let transaction = ben.prepare_deletion(&id, &changed).unwrap();
        ben.deliver_deletion(&id, &changed, &transaction).unwrap();
        assert_eq!(texts(&ben, &id), ["eins", "dreizehn"]);
        for client in [&anna, &ben, &phone] {
            sync_until_texts(client, &id, &["eins", "dreizehn"]);
        }
        let stored = events(&anna, &id);
        assert_eq!(edits(&stored), 0, "{stored:#?}");
        let message = stored.iter().find(|e| e["event_id"] == *changed).unwrap();
        assert_eq!(message["content"], serde_json::json!({}));
    }

    // --- After a restart they do not come back ---
    drop(ben);
    let ben = Client::restore(http(), store(&flash)).unwrap().unwrap();
    for id in rooms {
        sync_until(&ben, "room", |c| c.with_room(&id, |_| ()).is_some());
        while ben.load_older(&id).unwrap() {}
        assert_eq!(texts(&ben, &id), ["eins", "dreizehn"]);
    }
    for client in [anna, ben, phone] {
        client.logout().unwrap();
    }
}

/// Lets the first deletion through and then only every second one.
struct Limited(Arc<dyn Http>, AtomicUsize);

impl Http for Limited {
    fn send(
        &self,
        request: http::Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<http::Response<Vec<u8>>, String> {
        let redacts = request.uri().path().contains("/redact/");
        if redacts && self.1.fetch_add(1, Ordering::SeqCst) % 2 == 1 {
            let body = r#"{"errcode": "M_LIMIT_EXCEEDED", "error": "", "retry_after_ms": 100}"#;
            let answer = http::Response::builder().status(429).body(body.into());
            return Ok(answer.unwrap());
        }
        self.0.send(request, timeout)
    }
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn old_texts_are_deleted_although_the_server_is_slow() {
    let user = new_account("limited");
    let network = Arc::new(Limited(http(), Default::default()));
    let kv = store(&MemoryFlash::new(8 << 20));
    let ben = Client::login(network.clone(), kv, &server(), &user, &user, "p4m test").unwrap();
    ben.sync(NO_WAIT).unwrap();
    let (anna, _) = login("anna");
    let id = room(&anna, &ben, false);
    ben.send_text(&id, "eins").unwrap();
    sync_until_texts(&ben, &id, &["eins"]);
    let message = id_of(&ben, &id, "eins");
    for text in ["zwei", "drei", "vier"] {
        edit(&ben, &id, &message, text);
    }
    let transaction = ben.prepare_deletion(&id, &message).unwrap();
    ben.deliver_deletion(&id, &message, &transaction).unwrap();
    // One message and three edits, each of those refused once.
    assert_eq!(network.1.load(Ordering::SeqCst), 7);
    let stored = format!("{:?}", events(&anna, &id));
    for text in ["eins", "zwei", "drei", "vier"] {
        assert!(!stored.contains(text), "{text} is left: {stored}");
    }
    anna.logout().unwrap();
    ben.logout().unwrap();
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn a_change_that_the_server_refuses_is_not_lost() {
    let (anna, _) = login("anna");
    let (ben, _) = login("ben");
    let id = room(&anna, &ben, false);
    ben.send_text(&id, "alt").unwrap();
    sync_until_texts(&ben, &id, &["alt"]);
    let message = id_of(&ben, &id, "alt");
    let edit = ben.prepare_edit(&id, &message, "neu").unwrap();
    let kick = ruma::api::client::membership::kick_user::v3::Request::new(
        id.clone(),
        ben.user().to_owned(),
    );
    anna.api().call(kick).unwrap();
    assert!(matches!(
        ben.deliver_edit(&id, &edit),
        Err(Error::Server(_))
    ));
    let shown = |c: &Client| c.with_room(&id, |r| r.messages()[0].shown().clone());
    assert_eq!(shown(&ben), Some(Body::Text("neu".into())));
    assert_eq!(texts(&ben, &id), ["alt"]);
    assert_eq!(ben.retry_edit(&id, &edit.transaction), Some(edit.clone()));
    assert!(ben.deliver_edit(&id, &edit).is_err());
    assert!(ben.drop_edit(&id, &edit.transaction));
    assert_eq!(shown(&ben), Some(Body::Text("alt".into())));

    let transaction = ben.prepare_deletion(&id, &message).unwrap();
    let result = ben.deliver_deletion(&id, &message, &transaction);
    assert!(matches!(result, Err(Error::Server(_))));
    assert_eq!(texts(&ben, &id), ["alt"]);
    // It can be tried again.
    assert!(ben.prepare_deletion(&id, &message).is_some());
    anna.logout().unwrap();
    ben.logout().unwrap();
}

/// Right after a restart Synapse repeats its answer to the first sync of the last
/// life, with the number of one-time keys from back then.
#[test]
#[ignore = "needs testserver/up.sh"]
fn restarts_do_not_pile_up_keys_on_the_server() {
    use ruma::api::client::keys::upload_keys;
    let user = new_account("udo");
    let (mut udo, flash) = login_with(&user, &user);
    for _ in 0..3 {
        drop(udo);
        udo = Client::restore(http(), store(&flash)).unwrap().unwrap();
        udo.sync(NO_WAIT).unwrap();
    }
    let answer = udo.api().call(upload_keys::v3::Request::new()).unwrap();
    let keys: Vec<u64> = answer
        .one_time_key_counts
        .into_values()
        .map(u64::from)
        .collect();
    assert_eq!(keys, [50]);
    udo.logout().unwrap();
}

/// A network with trouble in requests whose path contains a text: the server gets
/// them, but its answer is lost or another one.
struct Trouble {
    http: Arc<dyn Http>,
    path: Mutex<Option<&'static str>>,
    answer: Option<&'static str>,
}

impl Trouble {
    fn new(answer: Option<&'static str>) -> Arc<Self> {
        let path = Mutex::new(None);
        Arc::new(Self {
            http: http(),
            path,
            answer,
        })
    }

    fn with(&self, path: Option<&'static str>) {
        *self.path.lock().unwrap() = path;
    }
}

impl Http for Trouble {
    fn send(
        &self,
        request: http::Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<http::Response<Vec<u8>>, String> {
        let trouble = *self.path.lock().unwrap();
        let hit = trouble.is_some_and(|path| request.uri().path().contains(path));
        let answer = self.http.send(request, timeout);
        match self.answer {
            _ if !hit => answer,
            None => Err("no answer".into()),
            Some(body) => {
                let answer = http::Response::builder().status(400).body(body.into());
                Ok(answer.unwrap())
            }
        }
    }
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn messages_go_out_although_the_server_refuses_more_keys() {
    use ruma::api::client::keys::claim_keys;
    let user = new_account("olaf");
    let full = r#"{"errcode": "M_TOO_LARGE", "error": "over the limit"}"#;
    let network = Trouble::new(Some(full));
    let kv = store(&MemoryFlash::new(8 << 20));
    let olaf = Client::login(network.clone(), kv, &server(), &user, &user, "p4m test");
    let olaf = olaf.unwrap();
    olaf.sync(NO_WAIT).unwrap();
    let (anna, _) = login("anna");
    let id = room(&anna, &olaf, true);
    // Olaf wants to upload new ones.
    for _ in 0..30 {
        let key = (olaf.device().into(), "signed_curve25519".into());
        let keys = [(olaf.user().to_owned(), [key].into())].into();
        anna.api().call(claim_keys::v3::Request::new(keys)).unwrap();
    }
    network.with(Some("/keys/upload"));
    olaf.sync(NO_WAIT).unwrap();
    olaf.send_text(&id, "trotzdem").unwrap();
    sync_until_texts(&anna, &id, &["trotzdem"]);
    anna.logout().unwrap();
    olaf.logout().unwrap();
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn an_unsent_message_survives_a_restart_and_arrives_once() {
    let user = new_account("rosa");
    let flash = MemoryFlash::new(8 << 20);
    let network = Trouble::new(None);
    let start = || {
        Client::restore(network.clone(), store(&flash))
            .unwrap()
            .unwrap()
    };
    let kv = store(&flash);
    let rosa = Client::login(network.clone(), kv, &server(), &user, &user, "p4m test");
    let rosa = rosa.unwrap();
    rosa.sync(NO_WAIT).unwrap();
    let (anna, _) = login("anna");
    let id = room(&anna, &rosa, true);
    let failed = |c: &Client| {
        c.with_room(&id, |room| {
            let failed = room.messages().iter();
            let failed = failed.filter(|m| m.state == SendState::Failed);
            failed.filter_map(|m| m.transaction.clone()).collect()
        })
    };

    network.with(Some("/send/m.room."));
    rosa.send_text(&id, "eins").unwrap_err();
    // The server has it, and says so in the first sync after the restart.
    drop(rosa);
    let rosa = start();
    rosa.sync(NO_WAIT).unwrap();
    assert_eq!(failed(&rosa), Some(Vec::<String>::new()));
    assert_eq!(texts(&rosa, &id), ["eins"]);

    // Or it does not, because there were many others since.
    rosa.send_text(&id, "zwei").unwrap_err();
    sync_until_texts(&anna, &id, &["eins", "zwei"]);
    let others: Vec<String> = (0..6).map(|i| format!("andere {i}")).collect();
    for text in &others {
        anna.send_text(&id, text).unwrap();
    }
    drop(rosa);
    network.with(None);
    let rosa = start();
    rosa.sync(NO_WAIT).unwrap();
    let unsent = failed(&rosa).unwrap();
    assert_eq!(unsent.len(), 1);
    let text = rosa.retry_text(&id, &unsent[0]).unwrap();
    assert_eq!(text, "zwei");
    rosa.deliver(&id, &unsent[0], &text).unwrap();
    rosa.load_older(&id).unwrap();
    let count = |c: &Client| texts(c, &id).iter().filter(|t| *t == "zwei").count();
    assert_eq!(count(&rosa), 1);
    sync_until(&anna, "last message", |c| {
        texts(c, &id).contains(&others[5])
    });
    assert_eq!(count(&anna), 1);

    // Nothing of it is left.
    drop(rosa);
    let rosa = start();
    rosa.sync(NO_WAIT).unwrap();
    assert_eq!(failed(&rosa), Some(Vec::new()));
    anna.logout().unwrap();
    rosa.logout().unwrap();
}

/// An account with a phone that is set up, and a room with a message in it.
fn account_with_history(name: &str) -> (String, Client, Client, OwnedRoomId) {
    let user = new_account(name);
    let (phone, _) = login_with(&user, &user);
    assert_eq!(phone.trust().unwrap(), Trust::NoIdentity);
    phone.create_identity().unwrap();
    assert_eq!(phone.trust().unwrap(), Trust::Verified);
    let (anna, _) = login("anna");
    let id = room(&anna, &phone, true);
    anna.send_text(&id, "aus alter Zeit").unwrap();
    sync_until_texts(&phone, &id, &["aus alter Zeit"]);
    (user, phone, anna, id)
}

fn see_unreadable(client: &Client, id: &RoomId) {
    sync_until_texts(client, id, &["Undecryptable"]);
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn the_recovery_key_opens_old_messages() {
    let (user, phone, anna, id) = account_with_history("eva");
    let key = phone.create_recovery().unwrap();
    assert!(phone.has_backup());

    let (display, flash) = login_with(&user, &user);
    see_unreadable(&display, &id);
    assert_eq!(display.trust().unwrap(), Trust::Unverified);
    assert!(!display.fetch_missing_keys().unwrap());
    let wrong = display.recover("EsTc 5rcT").err().unwrap();
    assert!(matches!(wrong, Error::WrongRecoveryKey), "{wrong}");

    display.recover(&key).unwrap();
    assert_eq!(display.trust().unwrap(), Trust::Verified);
    assert!(display.misses_keys());
    assert!(display.fetch_missing_keys().unwrap());
    assert_eq!(texts(&display, &id), ["aus alter Zeit"]);
    assert!(!display.misses_keys());

    // A message only the display was there for gets into the backup.
    phone.logout().unwrap();
    anna.sync(NO_WAIT).unwrap();
    anna.send_text(&id, "neu").unwrap();
    sync_until_texts(&display, &id, &["aus alter Zeit", "neu"]);
    display.back_up_keys().unwrap();
    // All of that is still so after a restart.
    drop(display);
    let display = Client::restore(http(), store(&flash)).unwrap().unwrap();
    display.sync(NO_WAIT).unwrap();
    assert!(display.has_backup());
    assert_eq!(display.trust().unwrap(), Trust::Verified);

    let (tablet, _) = login_with(&user, &user);
    tablet.recover(&key).unwrap();
    sync_until(&tablet, "rooms", |c| c.with_room(&id, |_| ()).is_some());
    tablet.fetch_missing_keys().unwrap();
    assert_eq!(texts(&tablet, &id), ["aus alter Zeit", "neu"]);
    for client in [&display, &tablet, &anna] {
        client.logout().unwrap();
    }
}

/// Up to the pictures, which have to be the same on both devices.
fn compare(display: &Client, phone: &Client) {
    // The phone has to know the new device, or it ignores what that sends.
    phone.sync(NO_WAIT).unwrap();
    display.request_verification().unwrap();
    sync_until(phone, "request", |c| {
        c.verification() == Some(Verification::Asked)
    });
    phone.accept_verification().unwrap();
    let start = std::time::Instant::now();
    loop {
        let pictures = (display.verification(), phone.verification());
        if let (Some(Verification::Compare(a)), Some(Verification::Compare(b))) = &pictures {
            assert_eq!(a, b);
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(15), "{pictures:?}");
        display.sync(Duration::from_millis(200)).unwrap();
        phone.sync(Duration::from_millis(200)).unwrap();
    }
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn another_device_verifies_this_one_and_hands_the_keys_over() {
    let (user, phone, anna, id) = account_with_history("ida");
    phone.create_recovery().unwrap();
    let (display, _) = login_with(&user, &user);
    see_unreadable(&display, &id);

    // Different pictures: nothing is trusted.
    compare(&display, &phone);
    display.finish_verification(false).unwrap();
    assert_eq!(display.verification(), Some(Verification::Stopped));
    sync_until(&phone, "end", |c| {
        c.verification() == Some(Verification::Stopped)
    });
    assert_eq!(display.trust().unwrap(), Trust::Unverified);

    compare(&display, &phone);
    display.finish_verification(true).unwrap();
    phone.finish_verification(true).unwrap();
    let start = std::time::Instant::now();
    while !display.has_backup() {
        assert!(start.elapsed() < Duration::from_secs(20), "no backup key");
        phone.sync(Duration::from_millis(200)).unwrap();
        display.sync(Duration::from_millis(200)).unwrap();
    }
    assert_eq!(display.verification(), Some(Verification::Done));
    assert_eq!(phone.verification(), Some(Verification::Done));
    assert_eq!(display.trust().unwrap(), Trust::Verified);
    display.close_verification().unwrap();
    assert_eq!(display.verification(), None);
    assert!(display.fetch_missing_keys().unwrap());
    assert_eq!(texts(&display, &id), ["aus alter Zeit"]);
    for client in [&display, &phone, &anna] {
        client.logout().unwrap();
    }
}

/// Both have agreed. The phone is done and has signed the display, which does not
/// know it yet.
fn phone_is_done(display: &Client, phone: &Client) {
    compare(display, phone);
    display.finish_verification(true).unwrap();
    phone.finish_verification(true).unwrap();
    display.sync(NO_WAIT).unwrap();
    sync_until(phone, "end", |c| {
        c.verification() == Some(Verification::Done)
    });
    assert_ne!(display.verification(), Some(Verification::Done));
}

fn wait_for_backup(display: &Client, phone: &Client) {
    let start = std::time::Instant::now();
    while !display.has_backup() {
        assert!(start.elapsed() < Duration::from_secs(20), "no backup key");
        phone.sync(Duration::from_millis(200)).unwrap();
        display.sync(Duration::from_millis(200)).unwrap();
    }
    assert_eq!(display.trust().unwrap(), Trust::Verified);
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn a_restart_before_the_end_of_a_verification_means_once_more() {
    let (user, phone, anna, _) = account_with_history("ute");
    phone.create_recovery().unwrap();
    let (display, flash) = login_with(&user, &user);
    phone_is_done(&display, &phone);
    drop(display);
    // The phone trusts us, but we have not checked the phone. It would not get us
    // the secrets either: we take them only from a device that we trust.
    let display = Client::restore(http(), store(&flash)).unwrap().unwrap();
    display.sync(NO_WAIT).unwrap();
    assert_eq!(display.trust().unwrap(), Trust::Unverified);
    phone.close_verification().unwrap();
    compare(&display, &phone);
    display.finish_verification(true).unwrap();
    phone.finish_verification(true).unwrap();
    wait_for_backup(&display, &phone);
    for client in [&display, &phone, &anna] {
        client.logout().unwrap();
    }
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn a_restart_at_the_end_of_a_verification_does_not_cost_the_backup() {
    let (user, phone, anna, id) = account_with_history("eli");
    phone.create_recovery().unwrap();
    let flash = MemoryFlash::new(8 << 20);
    let network = Trouble::new(None);
    let kv = store(&flash);
    let display = Client::login(network.clone(), kv, &server(), &user, &user, "p4m test");
    let display = display.unwrap();
    display.sync(NO_WAIT).unwrap();
    see_unreadable(&display, &id);
    phone_is_done(&display, &phone);
    // We are done too, but do not get to ask for the secrets.
    network.with(Some("/keys/query"));
    sync_until(&display, "end", |c| {
        c.verification() == Some(Verification::Done)
    });
    assert!(!display.has_backup());
    drop(display);

    let display = Client::restore(http(), store(&flash)).unwrap().unwrap();
    wait_for_backup(&display, &phone);
    assert!(display.fetch_missing_keys().unwrap());
    assert_eq!(texts(&display, &id), ["aus alter Zeit"]);
    for client in [&display, &phone, &anna] {
        client.logout().unwrap();
    }
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn a_chat_is_started_once() {
    let user = new_account("uli");
    let (uli, _) = login_with(&user, &user);
    let (anna, _) = login("anna");
    let id = uli.start_chat(anna.user()).unwrap();
    sync_until(&uli, "new room", |c| {
        c.with_room(&id, |r| r.encryption.is_some()) == Some(true)
    });
    assert_eq!(uli.start_chat(anna.user()).unwrap(), id);
    sync_until(&anna, "invitation", |c| {
        c.with_room(&id, |r| r.invited) == Some(true)
    });
    anna.join(&id).unwrap();
    // People one shares a room with can be found, as soon as the server noticed.
    let start = std::time::Instant::now();
    while !uli
        .search_people("anna")
        .unwrap()
        .iter()
        .any(|(user, _)| user == anna.user())
    {
        assert!(start.elapsed() < Duration::from_secs(20), "nobody found");
        std::thread::sleep(Duration::from_millis(300));
    }
    anna.leave(&id).unwrap();
    anna.logout().unwrap();
    uli.logout().unwrap();
}

/// Fill the store with keys of nobody up to so many percent, and return how many.
fn fill(client: &Client, percent: usize, backed_up: bool) -> usize {
    let nowhere = RoomId::parse("!nowhere:p4m.test").unwrap();
    let mut count = 0;
    while client.fullness() < percent && client.unsaved_keys() == 0 {
        client.import_made_up_keys(&nowhere, 50, backed_up).unwrap();
        count += 50;
    }
    count
}

/// Without a backup no key may be deleted. The login and all messages go on, only new
/// keys do not survive a restart.
#[test]
#[ignore = "needs testserver/up.sh"]
fn a_full_store_does_not_stop_anything() {
    let (user, friend) = (new_account("full"), new_account("friend"));
    let (display, flash) = login_with(&user, &user);
    let (anna, _) = login_with(&friend, &friend);
    let id = room(&anna, &display, true);
    anna.send_text(&id, "before").unwrap();
    sync_until_texts(&display, &id, &["before"]);

    let count = fill(&display, Kv::LIMIT, false);
    println!("full with {count} made-up sessions");
    display.import_made_up_keys(&id, 50, false).unwrap();
    assert!(display.unsaved_keys() > 0 && display.needs_room());
    let keys = display.key_counts().unwrap();
    display.make_room().unwrap();
    assert!(!display.needs_room(), "not again and again");
    assert_eq!(display.key_counts().unwrap(), keys, "nothing is deleted");

    // New sessions in both directions.
    let other = room(&anna, &display, true);
    anna.send_text(&other, "to the full one").unwrap();
    sync_until_texts(&display, &other, &["to the full one"]);
    display.send_text(&other, "from the full one").unwrap();
    sync_until_texts(&anna, &other, &["to the full one", "from the full one"]);
    assert!(display.fullness() < 80);

    drop(display);
    let display = Client::restore(http(), store(&flash)).unwrap().unwrap();
    display.sync(NO_WAIT).unwrap();
    sync_until_texts(&display, &id, &["before"]);
    let lost = "Undecryptable";
    sync_until_texts(&display, &other, &[lost, lost]);
    display.send_text(&other, "still here").unwrap();
    let all = ["to the full one", "from the full one", "still here"];
    sync_until_texts(&anna, &other, &all);
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn old_keys_make_room_and_come_back_from_the_backup() {
    let (user, friend) = (new_account("tidy"), new_account("pal"));
    let (display, flash) = login_with(&user, &user);
    let (anna, _) = login_with(&friend, &friend);
    display.create_identity().unwrap();
    display.create_recovery().unwrap();
    let id = room(&anna, &display, true);
    // Only here, and older than all others.
    let nowhere = RoomId::parse("!nowhere:p4m.test").unwrap();
    display.import_made_up_keys(&nowhere, 7, false).unwrap();
    anna.send_text(&id, "old").unwrap();
    sync_until_texts(&display, &id, &["old"]);
    assert_eq!(back_up(&display), 8, "with the 7");
    display.import_made_up_keys(&nowhere, 7, false).unwrap();

    let count = fill(&display, 60, true);
    println!("60 % with {count} made-up sessions");
    let (total, backed_up) = display.key_counts().unwrap();
    assert_eq!(total - backed_up, 7);
    assert!(display.needs_room());
    display.make_room().unwrap();
    let (left, left_backed_up) = display.key_counts().unwrap();
    println!("{total} sessions, {left} after making room");
    assert!(left < total && !display.needs_room());
    assert_eq!(left - left_backed_up, 7, "nobody else has these");
    assert!((40..=45).contains(&display.fullness()));

    // The key of the old message was among the first ones to go.
    drop(display);
    let display = Client::restore(http(), store(&flash)).unwrap().unwrap();
    display.sync(NO_WAIT).unwrap();
    sync_until_texts(&display, &id, &["Undecryptable"]);
    assert!(display.misses_keys() && display.fetch_missing_keys().unwrap());
    assert_eq!(texts(&display, &id), ["old"]);

    // Somebody deletes the backup: then our copies are the only ones.
    let info = get_latest_backup_info::v3::Request::new();
    let version = display.api().call(info).unwrap().version;
    fill(&display, 62, true);
    let before = display.key_counts().unwrap();
    let request = delete_backup_version::v3::Request::new(version);
    display.api().call(request).unwrap();
    display.make_room().unwrap();
    assert_eq!(display.key_counts().unwrap(), before);
}

/// Upload the new keys. Returns how many are in the backup.
fn back_up(display: &Client) -> u64 {
    display.back_up_keys().unwrap();
    let info = get_latest_backup_info::v3::Request::new();
    display.api().call(info).unwrap().count.into()
}
