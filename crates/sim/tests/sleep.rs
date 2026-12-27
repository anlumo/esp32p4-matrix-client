//! The sleep: what ends it, and what is on the screen afterwards.
//!
//!   ../testserver/up.sh
//!   cargo test -p p4m-sim --test sleep -- --ignored

mod common;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::calls::*;
use common::{device_as, new_account, page, person, server, texts};
use p4m_client::client::Client;
use p4m_ui::slint::{ComponentHandle, Model};
use p4m_ui::{AutoSleep, CallStep, Chat, DoNotDisturb, Login, Page};
use ruma::api::client::typing::create_typing_event::v3 as typing;
use ruma::UserId;

/// Longer than a message needs.
const QUIET: Duration = Duration::from_secs(3);

#[test]
#[ignore = "needs testserver/up.sh"]
fn sleep() {
    p4m_sim::host::start_log();
    let peer = Peer::new(&new_account("sanna"));
    let name = new_account("sleeper");
    let (mut device, matrix, _) = device_as(500, 660, || {});
    let login = device.sim.app.global::<Login>();
    login.invoke_login(server().into(), (&*name).into(), (&*name).into());
    drop(login);
    device.wait("chats", |sim| {
        page(sim) == Page::Chats && sim.app.global::<Chat>().get_loaded()
    });
    let own = UserId::parse(format!("@{name}:p4m.test")).unwrap();
    let anna = peer.matrix.client().unwrap();
    let room = anna.start_chat(&own).unwrap();
    device.wait("invitation", |sim| {
        sim.app.global::<Chat>().get_rooms().row_count() == 1
    });
    matrix.join(&room);
    device.wait("room", |sim| {
        let rooms = sim.app.global::<Chat>().get_rooms();
        rooms.row_data(0).is_some_and(|r| !r.invited)
    });
    device.sim.tap(200.0, 118.0);
    device.wait("us in the room", |_| {
        anna.with_room(&room, |r| r.has_joined(own.as_str())) == Some(true)
    });
    for i in 1..=30 {
        anna.send_text(&room, &format!("Nachricht {i}")).unwrap();
    }
    let last = |sim: &_| texts(sim).last().cloned().unwrap_or_default();
    device.wait("messages", |sim| last(sim) == "Nachricht 30");
    let client = matrix.client().unwrap();
    let unread = |client: &Client| client.with_room(&room, |r| r.unread);
    device.wait("read marker", |_| unread(&client) == Some(0));

    println!("--- The button, and the same picture afterwards ---");
    // In the middle of the conversation.
    device.sim.drag((800.0, 200.0), (800.0, 600.0));
    device.run(Duration::from_millis(500));
    device.sim.draw();
    let messages = (400, 80, 880, 540);
    let before = device.sim.area(messages);
    device.ui.press_button();
    assert!(device.ui.is_asleep());
    device.run(Duration::from_secs(1));
    device.ui.press_button();
    assert!(!device.ui.is_asleep());
    device.sim.draw();
    assert!(device.sim.area(messages) == before, "another place");

    println!("--- A touch wakes it and does nothing else, nor does a second one at once ---");
    device.ui.press_button();
    assert!(!device.ui.touch(true));
    assert!(!device.ui.is_asleep());
    assert!(!device.ui.touch(false));
    assert!(!device.ui.touch(true), "a double tap");
    assert!(!device.ui.touch(false));
    device.run(Duration::from_millis(600));
    assert!(device.ui.touch(true));
    assert!(device.ui.touch(false));
    device.sim.draw();
    assert!(device.sim.area(messages) == before, "another place");

    println!("--- Own messages, read marks and typing do not wake it ---");
    device.ui.press_button();
    let phone = person(&name, &name);
    phone.send_text(&room, "vom Handy").unwrap();
    let request = typing::Request::new(
        anna.user().to_owned(),
        room.clone(),
        typing::Typing::Yes(typing::TypingInfo::new(Duration::from_secs(5))),
    );
    anna.api().call(request).unwrap();
    device.run(QUIET);
    assert!(device.ui.is_asleep());
    let known = client.with_room(&room, |r| r.messages().len());

    println!("--- Do not disturb: no message wakes it, and none counts as read ---");
    device.sim.app.global::<DoNotDisturb>().set_on(true);
    peer.matrix.call(&room, false);
    device.run(QUIET);
    assert!(device.ui.is_asleep());
    assert!(!device.host.rings.load(Ordering::Relaxed));
    peer.matrix.hang_up();
    device.run(QUIET);
    // After the call, because a read marker only reaches as far as the last message.
    anna.send_text(&room, "psst").unwrap();
    device.wait("the message", |_| {
        client.with_room(&room, |r| r.messages().len()) > known
    });
    device.run(QUIET);
    assert!(device.ui.is_asleep());
    assert!(unread(&client) > Some(0), "nobody has seen it");
    phone.sync(Duration::ZERO).unwrap();
    phone.mark_read(&room).unwrap();
    device.wait("read on the phone", |_| unread(&client) == Some(0));
    device.sim.app.global::<DoNotDisturb>().set_on(false);
    device.run(QUIET);
    assert!(device.ui.is_asleep(), "it was there already");

    println!("--- A message wakes it, is there, and the place is the same ---");
    anna.send_text(&room, "wach auf").unwrap();
    let ui = device.ui.clone();
    device.wait("waking", |_| !ui.is_asleep());
    assert_eq!(last(&device.sim), "wach auf");
    device.wait("read marker", |_| unread(&client) == Some(0));
    device.sim.draw();
    assert!(device.sim.area(messages) == before, "another place");
    device.sim.shoot("sleep-1-awake");
    device.run(QUIET);
    assert!(!device.ui.is_asleep(), "it stays awake");

    println!("--- A call wakes it and rings; the button does nothing then ---");
    device.ui.press_button();
    device.run(Duration::from_secs(1));
    peer.matrix.call(&room, false);
    device.wait("ringing", |sim| step(sim) == CallStep::Incoming);
    assert!(!device.ui.is_asleep());
    assert!(device.host.rings.load(Ordering::Relaxed));
    device.ui.press_button();
    assert!(!device.ui.is_asleep());
    tap(&mut device, ACCEPT);
    talk(&mut device, &peer);
    device.ui.press_button();
    assert!(!device.ui.is_asleep());
    let ui = device.ui.clone();
    let after = |minutes: u64| Instant::now() + Duration::from_secs(60 * minutes);
    ui.idle(false, after(600));
    assert!(!ui.is_asleep(), "not in a call");
    hang_up(&mut device);
    over(&mut device, &peer);

    println!("--- Unused, it falls asleep by itself ---");
    // The call seems to have ended in ten hours, so begin again.
    ui.press_button();
    ui.press_button();
    ui.idle(false, after(4));
    assert!(!ui.is_asleep());
    ui.idle(true, after(4));
    ui.idle(false, after(8));
    assert!(!ui.is_asleep(), "somebody touched it");
    ui.idle(false, after(10));
    assert!(ui.is_asleep());
    anna.send_text(&room, "bist du noch da?").unwrap();
    device.wait("waking", |_| !ui.is_asleep());
    assert_eq!(last(&device.sim), "bist du noch da?");
    ui.idle(false, after(4));
    assert!(!ui.is_asleep(), "time to read it");
    device.sim.app.global::<AutoSleep>().set_minutes(0);
    ui.idle(false, after(6000));
    assert!(!ui.is_asleep(), "never");
    device.sim.app.global::<AutoSleep>().set_minutes(1);
    ui.idle(false, after(2));
    assert!(ui.is_asleep());
    ui.press_button();

    println!("--- A lost connection stays in the dark ---");
    device.ui.press_button();
    device.ui.update(p4m_app::matrix::Update::Online(false));
    device.ui.update(p4m_app::matrix::Update::Online(true));
    assert!(device.ui.is_asleep());
}
