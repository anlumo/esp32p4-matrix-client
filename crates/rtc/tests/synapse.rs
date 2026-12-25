//! LiveKit addresses and tokens from the local test server. Element Web takes part in
//! testserver/test_signalling.py.
//!
//!   ../testserver/up.sh
//!   cargo test -p p4m-rtc --test synapse -- --ignored

use std::path::Path;
use std::sync::Arc;

use p4m_client::api::{Error, Result};
use p4m_client::client::Client;
use p4m_client::pc::http;
use p4m_core::kv::{Kv, MemoryFlash};
use p4m_rtc::member::{Intent, Own};
use p4m_rtc::transport::{self, Access, Role, Transport};
use ruma::api::client::room::create_room;
use ruma::{OwnedRoomId, RoomId, room_id};

fn server_data(file: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testserver/data");
    std::fs::read_to_string(path.join(file)).expect("start testserver/up.sh first")
}

fn anna() -> Client {
    let env = server_data("env");
    let host = env.lines().find_map(|l| l.strip_prefix("HOST_IP="));
    let accounts = server_data("accounts");
    let mut words = accounts.lines().filter_map(|l| l.split_once(' '));
    let password = words.find(|(name, _)| *name == "anna").unwrap().1;
    let kv = Arc::new(Kv::open(Box::new(MemoryFlash::new(8 << 20))).unwrap());
    let server = format!("http://{}:18008", host.unwrap());
    Client::login(http(), kv, &server, "anna", password, "p4m test").unwrap()
}

fn ask(client: &Client, room: &RoomId, transport: &Transport) -> Result<Access> {
    let own = Own {
        user: client.user().to_string(),
        device: client.device().into(),
        intent: Intent::Audio,
        transport: transport.clone(),
    };
    transport::access(client, room, &own, transport, client.user(), Role::Send)
}

/// The two ways to a token: through the homeserver and from the service itself.
fn both(transport: &Transport) -> [Transport; 2] {
    let mut homeserver = transport.clone();
    homeserver.service = None;
    let mut service = transport.clone();
    service.url = None;
    [homeserver, service]
}

fn new_room(client: &Client) -> OwnedRoomId {
    let request = create_room::v3::Request::new();
    client.api().call(request).unwrap().room_id
}

fn code(result: Result<Access>) -> String {
    match result.err() {
        Some(Error::Server(e)) => e.code,
        Some(e) => e.to_string(),
        None => "a token".into(),
    }
}

/// Up to the point where the service has to reach LiveKit.
#[test]
#[ignore = "needs testserver/up.sh"]
fn requests_for_tokens_are_understood_and_checked() {
    let anna = anna();
    let found = transport::discover(&anna).unwrap().unwrap();
    assert!(found.url.is_some() && found.service.is_some());
    // The service knows who we are, and that we are not in that room.
    let [homeserver, service] = both(&found);
    let nowhere = room_id!("!nowhere:p4m.test");
    assert_eq!(code(ask(&anna, nowhere, &homeserver)), "M_FORBIDDEN");
    // Asked directly, it has to find p4m.test to check our proof, and cannot unless
    // the test server has a name and HTTPS. The request itself was understood.
    let answer = code(ask(&anna, nowhere, &service));
    assert!(
        matches!(&*answer, "M_FORBIDDEN" | "M_UNAUTHORIZED"),
        "{answer}"
    );
    let mut other = homeserver;
    other.url = Some("ws://192.0.2.1".into());
    let answer = ask(&anna, &new_room(&anna), &other);
    assert_eq!(code(answer), "M_INVALID_PARAM");
    anna.logout().unwrap();
}

fn get_token(way: usize) {
    let anna = anna();
    let found = transport::discover(&anna).unwrap().unwrap();
    let token = ask(&anna, &new_room(&anna), &both(&found)[way]);
    anna.logout().unwrap();
    let token = token.unwrap();
    assert!(token.may_send && !token.room.is_empty());
    let own = Own {
        user: anna.user().to_string(),
        device: anna.device().into(),
        intent: Intent::Audio,
        transport: found,
    };
    // Under this name the others look for us.
    assert_eq!(own.identities()[way], token.identity);
}

/// Fails after 30 s if a firewall keeps lk-jwt-service from LiveKit.
#[test]
#[ignore = "needs testserver/up.sh"]
fn the_homeserver_gives_a_token() {
    get_token(0);
}

/// Fails with `M_UNAUTHORIZED` unless lk-jwt-service finds p4m.test over HTTPS.
#[test]
#[ignore = "needs testserver/up.sh"]
fn the_older_service_gives_a_token() {
    get_token(1);
}
