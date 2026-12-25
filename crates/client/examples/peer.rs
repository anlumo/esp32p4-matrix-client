//! Somebody to chat with, for tests of the board: "anna" on the local test server
//! invites @board into a new encrypted room, writes, and answers what it says.
//!
//!   cargo run -p p4m-client --features pc --example peer -- <seconds>

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use p4m_client::client::Client;
use p4m_client::room::Body;
use p4m_core::kv::{Kv, MemoryFlash};
use ruma::api::client::membership::invite_user;
use ruma::api::client::room::create_room;
use ruma::api::client::state::send_state_event;
use ruma::events::EmptyStateKey;
use ruma::events::room::encryption::RoomEncryptionEventContent;

const BOARD: &str = "@board:p4m.test";

fn data(file: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testserver/data");
    std::fs::read_to_string(path.join(file)).expect("start testserver/up.sh first")
}

fn main() {
    let seconds = std::env::args().nth(1).map_or(600, |s| s.parse().unwrap());
    let end = Instant::now() + Duration::from_secs(seconds);
    let (env, accounts) = (data("env"), data("accounts"));
    let host = env
        .lines()
        .find_map(|l| l.strip_prefix("HOST_IP="))
        .unwrap();
    let password = accounts
        .lines()
        .find_map(|l| l.strip_prefix("anna "))
        .unwrap();
    let anna = Client::login(
        p4m_client::pc::http(),
        Arc::new(Kv::open(Box::new(MemoryFlash::new(8 << 20))).unwrap()),
        &format!("http://{host}:18008"),
        "anna",
        password,
        "peer",
    )
    .unwrap();
    anna.sync(Duration::ZERO).unwrap();

    let mut request = create_room::v3::Request::new();
    request.name = Some("Testraum".into());
    let id = anna.api().call(request).unwrap().room_id;
    let content = RoomEncryptionEventContent::with_recommended_defaults();
    let request = send_state_event::v3::Request::new(id.clone(), &EmptyStateKey, &content);
    anna.api().call(request.unwrap()).unwrap();
    let guest = invite_user::v3::InviteUserId::new(ruma::UserId::parse(BOARD).unwrap());
    let guest = invite_user::v3::InvitationRecipient::UserId(guest);
    let request = invite_user::v3::Request::new(id.clone(), guest);
    anna.api().call(request).unwrap();
    println!("invited {BOARD} to {id}");

    let start = Instant::now();
    let joined = || {
        let request = ruma::api::client::membership::joined_members::v3::Request::new(id.clone());
        let members = anna.api().call(request).unwrap().joined;
        members.keys().any(|user| user == BOARD)
    };
    while !joined() {
        assert!(Instant::now() < end, "nobody joined");
        std::thread::sleep(Duration::from_millis(500));
    }
    println!("joined after {:.1} s", start.elapsed().as_secs_f32());
    anna.sync(Duration::ZERO).unwrap();
    for text in ["Hallo Display!", "Kannst du das lesen? äöü ß € 🎉"] {
        anna.send_text(&id, text).unwrap();
    }

    let mut answered = 0;
    while Instant::now() < end {
        if let Err(e) = anna.sync(Duration::from_secs(5)) {
            println!("sync: {e}");
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        let bodies: Option<Vec<Body>> = anna.with_room(&id, |room| {
            let from_board = room.messages().iter().filter(|m| m.sender == BOARD);
            from_board.map(|m| m.body.clone()).collect()
        });
        for body in bodies.unwrap_or_default().iter().skip(answered) {
            println!("board: {body:?}");
            if let Body::Text(text) = body {
                anna.send_text(&id, &format!("Echo: {text}")).unwrap();
            }
            answered += 1;
        }
    }
    anna.logout().unwrap();
}
