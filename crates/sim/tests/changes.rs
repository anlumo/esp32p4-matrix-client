//! Editing and deleting our own messages with the test server, also when the network hangs
//! or breaks down meanwhile.
//!
//!   ../testserver/up.sh
//!   cargo test -p p4m-sim --test changes -- --ignored

mod common;

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::gate::start;
use common::{new_account, notes, person, server, texts, Device};
use p4m_client::client::Client;
use p4m_client::room::Body;
use p4m_core::kv::MemoryFlash;
use p4m_sim::Sim;
use p4m_ui::slint::{ComponentHandle, Model};
use p4m_ui::Chat;
use ruma::{RoomId, UserId};

/// The last message, and the buttons in it: "Bearbeiten" or "Erneut senden", and
/// "Löschen", "Verwerfen" or "Abbrechen".
const LAST: (f32, f32) = (1200.0, 600.0);
const LEFT: (f32, f32) = (1006.0, 586.0);
const RIGHT: (f32, f32) = (1180.0, 586.0);
const FIRST_ROOM: (f32, f32) = (200.0, 118.0);
const HEADING: (f32, f32) = (800.0, 38.0);

fn tap(device: &mut Device, (x, y): (f32, f32)) {
    device.sim.tap(x, y);
    device.run(Duration::from_millis(100));
}

/// Put something behind the text of the last message.
fn add(device: &mut Device, text: &str) {
    tap(device, LAST);
    tap(device, LEFT);
    device.sim.type_text(text);
    device.sim.accept();
    device.run(Duration::from_millis(50));
}

fn last_note(sim: &Sim) -> String {
    notes(sim).pop().unwrap_or_default()
}

fn failure(sim: &Sim) -> String {
    sim.app.global::<Chat>().get_failure().into()
}

/// Until Anna reads this.
fn reads(anna: &Client, room: &RoomId, expected: &[&str]) {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let texts = anna.with_room(room, |r| {
            let texts = r.messages().iter().map(|m| match &m.body {
                Body::Text(text) => text.clone(),
                other => format!("{other:?}"),
            });
            texts.collect::<Vec<_>>()
        });
        if texts.as_deref().is_some_and(|t| t == expected) {
            return;
        }
        assert!(Instant::now() < end, "{texts:?} instead of {expected:?}");
        anna.sync(Duration::from_millis(500)).unwrap();
    }
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn our_messages_are_changed_with_a_bad_network() {
    let (user, friend) = (new_account("changes"), new_account("changesfriend"));
    let anna = person(&friend, &friend);
    let shots = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/shots");
    let flash = MemoryFlash::new(8 << 20);
    let (mut device, matrix, gate) = start(Sim::new(&shots), &flash);
    matrix.login(server(), user.clone(), user.clone());
    let loaded = |sim: &Sim| sim.app.global::<Chat>().get_loaded();
    device.wait("chats", loaded);
    let user = UserId::parse(format!("@{user}:p4m.test")).unwrap();
    let room = anna.start_chat(&user).unwrap();
    device.wait("invitation", |sim| {
        sim.app.global::<Chat>().get_rooms().row_count() == 1
    });
    matrix.join(&room);
    device.wait("room", |sim| {
        let rooms = sim.app.global::<Chat>().get_rooms();
        rooms.iter().any(|r| !r.invited)
    });
    tap(&mut device, FIRST_ROOM);
    anna.sync(Duration::ZERO).unwrap();
    anna.send_text(&room, "Wann kommst du?").unwrap();
    device.wait("question", |sim| texts(sim) == ["Wann kommst du?"]);
    device.sim.tap(800.0, 680.0);
    device.sim.type_text("Um acht");
    device.sim.accept();
    device.wait("sent message", |sim| {
        texts(sim).len() == 2 && !last_note(sim).contains("wird")
    });
    tap(&mut device, HEADING);
    let both = |text: &str| vec!["Wann kommst du?".to_string(), text.to_string()];

    // --- The new text is there at once ---
    gate.stuck.store(true, Ordering::SeqCst);
    add(&mut device, " oder neun");
    assert_eq!(texts(&device.sim), both("Um acht oder neun"));
    assert_eq!(last_note(&device.sim), "wird geändert…");
    device.sim.shoot("changes-1-on-its-way");
    // Nothing else can be done with it meanwhile.
    tap(&mut device, LAST);
    let row = |sim: &Sim| {
        let rows = sim.app.global::<Chat>().get_messages();
        rows.iter().last().unwrap()
    };
    assert!(row(&device.sim).id.is_empty());
    gate.stuck.store(false, Ordering::SeqCst);
    device.wait("edited", |sim| last_note(sim).starts_with("bearbeitet"));
    reads(&anna, &room, &["Wann kommst du?", "Um acht oder neun"]);
    device.sim.shoot("changes-2-edited");

    // --- No network: send it again, or forget it ---
    gate.broken.store(true, Ordering::SeqCst);
    add(&mut device, "!");
    device.wait("failed edit", |sim| row(sim).failed);
    assert_eq!(texts(&device.sim), both("Um acht oder neun!"));
    assert!(last_note(&device.sim).starts_with("Änderung nicht gesendet"));
    assert!(failure(&device.sim).starts_with("Bearbeiten hat nicht geklappt"));
    device.sim.shoot("changes-3-failed");
    gate.broken.store(false, Ordering::SeqCst);
    tap(&mut device, LEFT);
    device.wait("edited", |sim| last_note(sim).starts_with("bearbeitet"));
    reads(&anna, &room, &["Wann kommst du?", "Um acht oder neun!"]);

    gate.broken.store(true, Ordering::SeqCst);
    add(&mut device, "!!");
    device.wait("failed edit", |sim| row(sim).failed);
    tap(&mut device, RIGHT);
    assert_eq!(texts(&device.sim), both("Um acht oder neun!"));
    assert!(last_note(&device.sim).starts_with("bearbeitet"));

    // The same text once more is not sent at all.
    let requests = gate.waiting.load(Ordering::SeqCst);
    add(&mut device, "");
    assert_eq!(gate.waiting.load(Ordering::SeqCst), requests);

    // --- Deleting: it stays if that fails ---
    let delete = |device: &mut Device| {
        tap(device, LAST);
        tap(device, RIGHT);
        tap(device, LEFT);
    };
    delete(&mut device);
    device.wait("failure", |sim| {
        failure(sim).starts_with("Löschen hat nicht")
    });
    assert_eq!(texts(&device.sim), both("Um acht oder neun!"));
    assert!(last_note(&device.sim).starts_with("bearbeitet"));
    device.sim.shoot("changes-4-not-deleted");
    gate.broken.store(false, Ordering::SeqCst);
    delete(&mut device);
    device.wait("one message less", |sim| texts(sim) == ["Wann kommst du?"]);
    reads(&anna, &room, &["Wann kommst du?"]);
    device.sim.shoot("changes-5-deleted");

    // --- And it does not come back ---
    anna.send_text(&room, "Hallo?").unwrap();
    device.wait("another message", |sim| texts(sim).len() == 2);
    let flash = flash.copy();
    let Device { mut sim, .. } = device;
    sim.restart();
    let (mut device, matrix, _) = start(sim, &flash);
    device.wait("chats", loaded);
    tap(&mut device, FIRST_ROOM);
    device.wait("messages", |sim| !texts(sim).is_empty());
    device.run(Duration::from_secs(2));
    assert_eq!(texts(&device.sim), ["Wann kommst du?", "Hallo?"]);
    matrix.client().unwrap().logout().unwrap();
    anna.logout().unwrap();
}
