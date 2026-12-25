//! Logging out has to work when the server is gone for good.

mod common;

use p4m_core::channel::channel;
use std::time::{Duration, Instant};

use common::store;
use p4m_app::matrix::{Matrix, Update};
use p4m_core::kv::Batch;
use p4m_sim::host::PcHost;

#[test]
fn logout_without_the_server() {
    let kv = store();
    let mut batch = Batch::default();
    // Nobody listens there.
    let login = br#"{"base_url": "http://127.0.0.1:1", "user": "@anna:example.org",
                     "device": "ABCDEFGH", "token": "none"}"#;
    batch.put("login".to_string(), login.to_vec());
    kv.write(batch).unwrap();

    let (updates, inbox) = channel();
    let matrix = Matrix::start(PcHost::new(updates, 500, 660), kv.clone(), "test".into());
    let end = Instant::now() + Duration::from_secs(20);
    let wait = |what: fn(&Update) -> bool| {
        while !what(&inbox.recv_timeout(end - Instant::now()).expect("an update")) {}
    };
    matrix.network_is_up();
    wait(|update| matches!(update, Update::Online(false)));
    assert!(kv.used() > 0);
    matrix.logout();
    wait(|update| matches!(update, Update::LoggedOut(None)));
    assert_eq!(kv.used(), 0);
}
