//! Verification of the device and new chats, on the real screens against the local
//! test server.
//!
//!   ../testserver/up.sh
//!   cargo test -p p4m-sim --test trust -- --ignored

mod common;

use std::time::Duration;

use common::{device, new_account, page, password, person, server, texts};
use p4m_client::trust::Verification;
use p4m_core::sas::PICTURES;
use p4m_ui::slint::{ComponentHandle, Model};
use p4m_ui::{Chat, Login, Page, People, TrustLevel, Verify, VerifyStep};

const MOMENT: Duration = Duration::from_millis(50);

#[test]
#[ignore = "needs testserver/up.sh"]
fn both_ways_to_verify_and_a_new_chat() {
    // --- An account with a phone and an old message ---
    let user = new_account("mia");
    let phone = person(&user, &user);
    phone.create_identity().unwrap();
    let key = phone.create_recovery().unwrap();
    let anna = person("anna", &password("anna"));
    let room = phone.start_chat(anna.user()).unwrap();
    let anna_joined = || {
        let member = phone.with_room(&room, |r| r.recipients().count());
        phone.sync(MOMENT).unwrap();
        member == Some(2)
    };
    anna.join(&room).unwrap();
    while !anna_joined() {}
    phone.send_text(&room, "aus alter Zeit").unwrap();
    phone.back_up_keys().unwrap();

    // --- With the phone ---
    let (mut device, _, _) = device(|| {});
    let login = |device: &common::Device| {
        let login = device.sim.app.global::<Login>();
        login.invoke_login(server().into(), (&*user).into(), (&*user).into());
    };
    login(&device);
    let trust = |sim: &p4m_sim::Sim| sim.app.global::<Verify>().get_trust();
    let step = |sim: &p4m_sim::Sim| sim.app.global::<Verify>().get_step();
    device.wait("unverified device", |sim| {
        page(sim) == Page::Chats && trust(sim) == TrustLevel::Unverified
    });
    device.sim.shoot("verify-1-banner");
    phone.sync(MOMENT).unwrap();
    device.sim.tap(200.0, 76.0 + 24.0);
    device.sim.shoot("verify-2-choose");
    assert_eq!(page(&device.sim), Page::Verify);
    device.sim.app.global::<Verify>().invoke_ask_device();
    device.sim.shoot("verify-3-waiting");
    device.wait("request on the phone", |_| {
        phone.sync(MOMENT).unwrap();
        phone.verification() == Some(Verification::Asked)
    });
    phone.accept_verification().unwrap();
    device.wait("pictures", |sim| {
        phone.sync(MOMENT).unwrap();
        step(sim) == VerifyStep::Compare
            && matches!(phone.verification(), Some(Verification::Compare(_)))
    });
    let Some(Verification::Compare(numbers)) = phone.verification() else {
        unreachable!()
    };
    let shown = device.sim.app.global::<Verify>().get_pictures();
    let shown: Vec<String> = shown.iter().map(|p| p.name.into()).collect();
    assert_eq!(shown, numbers.map(|n| PICTURES[usize::from(n)].1));
    device.sim.shoot("verify-4-compare");
    device.sim.app.global::<Verify>().invoke_finish(true);
    phone.finish_verification(true).unwrap();
    device.wait("verified device with the backup", |sim| {
        phone.sync(MOMENT).unwrap();
        let verify = sim.app.global::<Verify>();
        step(sim) == VerifyStep::Done && verify.get_backup() && trust(sim) == TrustLevel::Verified
    });
    device.sim.shoot("verify-5-done");
    device.sim.app.global::<Verify>().invoke_close();
    device
        .sim
        .app
        .global::<Chat>()
        .invoke_open(room.as_str().into());
    let last = |sim: &p4m_sim::Sim| texts(sim).last().cloned();
    device.wait("old message", |sim| {
        last(sim).as_deref() == Some("aus alter Zeit")
    });

    // --- With the recovery key ---
    device.sim.app.global::<Chat>().invoke_logout();
    device.wait("login page", |sim| page(sim) == Page::Login);
    login(&device);
    device.wait("unverified device", |sim| {
        page(sim) == Page::Chats && trust(sim) == TrustLevel::Unverified
    });
    device.sim.app.global::<Verify>().invoke_open();
    device.sim.app.global::<Verify>().set_step(VerifyStep::Key);
    device.sim.update();
    device.sim.type_text("EsTc falsch");
    device.sim.accept();
    device.wait("error message", |sim| {
        !sim.app.global::<Verify>().get_error().is_empty()
    });
    device.sim.shoot("verify-6-wrong-key");
    // The typed key is still there, to correct it.
    assert_eq!(device.sim.app.global::<Verify>().get_key(), "EsTc falsch");
    for _ in 0.."EsTc falsch".len() {
        let keys = device.sim.app.global::<p4m_ui::KeyboardInput>();
        keys.invoke_backspace();
    }
    device.sim.type_text(&key);
    device.sim.accept();
    device.wait("verified device with the backup", |sim| {
        step(sim) == VerifyStep::Done && trust(sim) == TrustLevel::Verified
    });
    device.sim.app.global::<Verify>().invoke_close();
    device
        .sim
        .app
        .global::<Chat>()
        .invoke_open(room.as_str().into());
    device.wait("old message", |sim| {
        last(sim).as_deref() == Some("aus alter Zeit")
    });

    // --- A new chat ---
    device.sim.update();
    device.sim.tap(294.0, 38.0);
    assert_eq!(page(&device.sim), Page::People);
    device.sim.type_text("@ben:p4m.test");
    device.sim.accept();
    device.wait("Ben", |sim| {
        !sim.app.global::<People>().get_busy()
            && sim.app.global::<People>().get_found().row_count() > 0
    });
    device.sim.shoot("people-found");
    device.sim.tap(300.0, 158.0 + 40.0);
    device.wait("open chat", |sim| {
        let chat = sim.app.global::<Chat>();
        page(sim) == Page::Chats && chat.get_title() == "ben" && chat.get_encrypted()
    });
    device.sim.shoot("people-new-chat");
    device.sim.app.global::<Chat>().invoke_logout();
    device.wait("login page", |sim| page(sim) == Page::Login);
    for client in [&phone, &anna] {
        client.logout().unwrap();
    }
}
