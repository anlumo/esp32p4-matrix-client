//! A store full of message keys, in the whole app.
//!
//!   ../testserver/up.sh
//!   cargo test -p p4m-sim --test full_store -- --ignored

mod common;

use std::time::Duration;

use common::{device, new_account, person, server, texts};
use p4m_ui::slint::{ComponentHandle, Model};
use p4m_ui::Chat;
use ruma::{RoomId, UserId};

#[test]
#[ignore = "needs testserver/up.sh"]
fn a_backup_makes_room() {
    let (user, friend) = (new_account("stuffed"), new_account("visitor"));
    let anna = person(&friend, &friend);
    let (mut device, matrix, kv) = device(|| {});
    matrix.login(server(), user.clone(), user.clone());
    device.wait("chats", |sim| sim.app.global::<Chat>().get_loaded());
    let client = matrix.client().unwrap();
    let nowhere = RoomId::parse("!nowhere:p4m.test").unwrap();
    while client.unsaved_keys() < 100 {
        client.import_made_up_keys(&nowhere, 50, false).unwrap();
    }

    // --- Without a backup: everything goes on, and the user hears about it ---
    let room = anna
        .start_chat(&UserId::parse(format!("@{user}:p4m.test")).unwrap())
        .unwrap();
    let failure = |sim: &p4m_sim::Sim| String::from(sim.app.global::<Chat>().get_failure());
    device.wait("message", |sim| failure(sim).starts_with("Speicher voll"));
    device.wait("invitation", |sim| {
        sim.app.global::<Chat>().get_rooms().row_count() == 1
    });
    device.sim.shoot("full-store");
    let keys = client.key_counts().unwrap().0;
    matrix.join(&room);
    device.wait("room", |sim| {
        let rooms = sim.app.global::<Chat>().get_rooms();
        rooms.iter().any(|r| !r.invited)
    });
    anna.sync(Duration::ZERO).unwrap();
    anna.send_text(&room, "Passt noch etwas hinein?").unwrap();
    device.sim.tap(200.0, 76.0 + 42.0);
    device.wait("text", |sim| texts(sim) == ["Passt noch etwas hinein?"]);
    device.sim.tap(800.0, 680.0);
    device.sim.type_text("Immer");
    device.sim.accept();
    device.wait("answer on its way", |sim| {
        let rows = sim.app.global::<Chat>().get_messages();
        rows.iter()
            .any(|m| m.text == "Immer" && !m.note.contains("wird"))
    });
    assert!(client.key_counts().unwrap().0 > keys, "nothing was deleted");

    // --- With one: all keys go there, then the oldest ones are deleted here ---
    client.create_identity().unwrap();
    client.create_recovery().unwrap();
    anna.send_text(&room, "Und jetzt?").unwrap();
    device.wait("room for keys", |_| {
        kv.percent() < 60 && client.unsaved_keys() == 0
    });
    let (total, backed_up) = client.key_counts().unwrap();
    println!("{keys} keys before, {total} now, {backed_up} of them in the backup");
    device.wait("text", |sim| texts(sim).len() == 3);
    client.logout().unwrap();
    anna.logout().unwrap();
}
