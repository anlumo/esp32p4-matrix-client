//! The whole app on the PC against the local test server: login, invitation,
//! encrypted chat and logout, operated by touch and keyboard.
//!
//!   ../testserver/up.sh
//!   cargo test -p p4m-sim --test live -- --ignored
//!
//! The pictures end up in target/shots.

mod common;

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use common::{device, notes, page, password, person, server, texts};
use p4m_client::client::Client;
use p4m_client::room::Body;
use p4m_ui::slint::{ComponentHandle, Model};
use p4m_ui::{Chat, Login, Page};
use ruma::api::client::membership::invite_user;
use ruma::api::client::room::create_room;
use ruma::api::client::state::send_state_event;
use ruma::events::room::encryption::RoomEncryptionEventContent;
use ruma::events::EmptyStateKey;
use ruma::OwnedRoomId;

fn invite(host: &Client, name: &str) -> OwnedRoomId {
    let mut request = create_room::v3::Request::new();
    request.name = Some(name.into());
    let id = host.api().call(request).unwrap().room_id;
    let content = RoomEncryptionEventContent::with_recommended_defaults();
    let request = send_state_event::v3::Request::new(id.clone(), &EmptyStateKey, &content);
    host.api().call(request.unwrap()).unwrap();
    let guest = ruma::UserId::parse("@board:p4m.test").unwrap();
    let guest = invite_user::v3::InviteUserId::new(guest);
    let guest = invite_user::v3::InvitationRecipient::UserId(guest);
    let request = invite_user::v3::Request::new(id.clone(), guest);
    host.api().call(request).unwrap();
    id
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn login_chat_and_logout() {
    let server = server();
    let anna = person("anna", &password("anna"));
    let wifi_opened = Rc::new(Cell::new(0));
    let count = wifi_opened.clone();
    let (mut device, matrix, kv) = device(move || count.set(count.get() + 1));

    // --- Login, first with a typing mistake ---
    assert_eq!(page(&device.sim), Page::Login);
    device.sim.type_text(&server);
    device.sim.accept();
    device.sim.type_text("board");
    device.sim.accept();
    device.sim.type_text("wrong");
    device.sim.shoot("login-1-typed");
    // Next to the buttons is nothing to hit.
    device.sim.tap(640.0, 40.0);
    assert_eq!(wifi_opened.get(), 0);
    device.sim.tap(1210.0, 38.0);
    assert_eq!(wifi_opened.get(), 1);
    device.sim.tap(640.0, 250.0);
    device.sim.accept();
    device.sim.shoot("login-2-busy");
    device.wait("error message", |sim| {
        !sim.app.global::<Login>().get_error().is_empty()
    });
    device.sim.shoot("login-3-wrong");
    let login = device.sim.app.global::<Login>();
    assert_eq!(login.get_error(), "Benutzername oder Passwort ist falsch");
    assert_eq!((login.get_busy(), kv.used()), (false, 0));
    drop(login);
    for _ in 0.."wrong".len() {
        device
            .sim
            .app
            .global::<p4m_ui::KeyboardInput>()
            .invoke_backspace();
    }
    device.sim.type_text(&password("board"));
    // The button this time.
    device.sim.tap(1150.0, 340.0);
    device.wait("chats", |sim| {
        page(sim) == Page::Chats && sim.app.global::<Chat>().get_loaded()
    });

    // --- Invitation ---
    let id = invite(&anna, "Weihnachten 🎄");
    device.wait("invitation", |sim| {
        let rooms = sim.app.global::<Chat>().get_rooms();
        rooms.iter().any(|r| r.invited && r.id == id.as_str())
    });
    // Invitations are on top.
    device.sim.tap(200.0, 76.0 + 42.0);
    device.sim.shoot("chat-1-invited");
    let chat = device.sim.app.global::<Chat>();
    assert_eq!(
        (chat.get_room().as_str(), chat.get_invited()),
        (id.as_str(), true)
    );
    drop(chat);
    device.sim.tap(765.0, 425.0);
    device.wait("joined room", |sim| {
        let chat = sim.app.global::<Chat>();
        !chat.get_invited() && chat.get_encrypted()
    });

    // --- Messages ---
    let start = Instant::now();
    while anna.with_room(&id, |r| r.recipients().count()) != Some(2)
        || !anna
            .with_room(&id, |r| r.knows_member("@board:p4m.test"))
            .unwrap()
    {
        assert!(start.elapsed() < Duration::from_secs(10));
        anna.sync(Duration::from_millis(500)).unwrap();
    }
    let long = "Bringst du den Wein mit? Ich habe schon eingekauft, aber für den Glühwein \
                fehlt noch etwas, und der Laden an der Ecke hat heute nur bis 14 Uhr offen.";
    let from_anna = ["Hallo!", long, "Und die Kekse 🎉"];
    for text in from_anna {
        anna.send_text(&id, text).unwrap();
    }
    device.wait("Anna's messages", |sim| texts(sim) == from_anna);
    device.sim.shoot("chat-2-messages");

    device.sim.tap(800.0, 680.0);
    device.sim.type_text("Klar, bringe ich mit 👍");
    device.sim.shoot("chat-3-typing");
    device.sim.accept();
    device.sim.shoot("chat-4-sending");
    device.wait("sent message", |sim| {
        texts(sim).len() == 4 && !notes(sim)[3].contains("gesendet")
    });
    let answered = |c: &Client| {
        let last = c.with_room(&id, |r| r.messages().last().map(|m| m.body.clone()));
        last.flatten() == Some(Body::Text("Klar, bringe ich mit 👍".into()))
    };
    let start = Instant::now();
    while !answered(&anna) {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "no answer at Anna's"
        );
        anna.sync(Duration::from_millis(500)).unwrap();
    }

    // --- More than fits: the newest stays in view ---
    for i in 1..=30 {
        anna.send_text(&id, &format!("Nachricht {i}")).unwrap();
    }
    device.wait("30 more messages", |sim| {
        texts(sim).last().is_some_and(|t| t == "Nachricht 30")
    });
    device.sim.shoot("chat-5-many");
    let client = matrix.client().unwrap();
    device.wait("read marker at the server", |_| {
        client.with_room(&id, |r| r.unread) == Some(0)
    });
    drop(client);

    // --- Tapping the title puts the keyboard away ---
    device.sim.tap(800.0, 38.0);
    device.sim.shoot("chat-7-no-keyboard");

    // --- Menu and logout ---
    device.sim.tap(360.0, 38.0);
    device.sim.tap(630.0, 190.0);
    device.sim.shoot("chat-6-menu");
    device.sim.app.global::<Chat>().invoke_logout();
    device.wait("login page", |sim| page(sim) == Page::Login);
    device.sim.shoot("login-4-again");
    assert_eq!(kv.used(), 0);
    assert!(texts(&device.sim).is_empty());
    anna.leave(&id).unwrap();
    anna.logout().unwrap();
}
