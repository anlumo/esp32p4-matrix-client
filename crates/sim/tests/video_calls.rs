//! Video calls between our own apps over the test server: one with screens, two without.
//! Above all: when the camera is on, and that nothing else than the user switches it on.
//!
//!   ../testserver/up.sh
//!   cargo test -p p4m-sim --test video_calls -- --ignored

mod common;

use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use common::calls::*;
use common::{device_as, new_account, page, server, Device};
use p4m_app::calls::{CameraState, Phase};
use p4m_ui::slint::{ComponentHandle, Model};
use p4m_ui::{Call, CallCamera, CallStep, Chat, Login, Page};
use ruma::api::client::room::create_room::v3::{Request, RoomPreset};
use ruma::serde::Raw;
use ruma::{OwnedRoomId, OwnedUserId, UserId};

fn camera(device: &Device) -> CallCamera {
    device.sim.app.global::<Call>().get_camera()
}

fn picture(device: &Device) -> bool {
    device.sim.app.global::<Call>().get_picture()
}

fn is_on(device: &Device) -> bool {
    device.host.camera.on.load(Relaxed)
}

fn starts(device: &Device) -> u32 {
    device.host.camera.starts.load(Relaxed)
}

fn pause(device: &mut Device, millis: u64) {
    let end = Instant::now() + Duration::from_millis(millis);
    device.wait("a moment", |_| Instant::now() >= end);
}

/// Their pictures arrive here.
fn we_see(device: &mut Device) {
    let seen = device.host.seen.clone();
    let before = seen.load(Relaxed);
    device.wait("their pictures", |_| seen.load(Relaxed) > before + 10);
}

fn they_see(device: &mut Device, peer: &Peer) {
    let before = peer.host.seen.load(Relaxed);
    device.wait("our pictures", |_| {
        peer.host.seen.load(Relaxed) > before + 10
    });
}

fn is_dark(device: &mut Device, what: &str) {
    let host = device.host.clone();
    let start = Instant::now();
    device.wait(what, |_| !host.camera.on.load(Relaxed));
    let time = start.elapsed();
    println!("the camera is off after {time:?}: {what}");
    assert!(time < Duration::from_secs(1), "{what}");
}

fn switch_off(device: &mut Device) {
    tap(device, CAMERA);
    is_dark(device, "switched off");
    device.wait("the button", |sim| {
        sim.app.global::<Call>().get_camera() == CallCamera::Off
    });
}

fn group(peer: &Peer, guests: &[OwnedUserId]) -> OwnedRoomId {
    let mut request = Request::new();
    request.preset = Some(RoomPreset::PrivateChat);
    request.name = Some("Gruppe".into());
    request.invite = guests.to_vec();
    let encryption = r#"{"type": "m.room.encryption", "state_key": "",
        "content": {"algorithm": "m.megolm.v1.aes-sha2"}}"#;
    request.initial_state = vec![Raw::from_json_string(encryption.into()).unwrap()];
    let levels = r#"{"events": {"org.matrix.msc3401.call.member": 0}}"#;
    let levels = Raw::from_json_string(levels.into()).unwrap();
    request.power_level_content_override = Some(levels);
    let client = peer.matrix.client().unwrap();
    client.api().call(request).unwrap().room_id
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn video_calls() {
    p4m_sim::host::start_log();
    let (anna, ben) = (new_account("anna"), new_account("ben"));
    let (peer, second) = (Peer::new(&anna), Peer::new(&ben));
    let name = new_account("display");
    let (mut device, matrix, _) = device_as(500, 660, || {});
    let login = device.sim.app.global::<Login>();
    login.invoke_login(server().into(), (&*name).into(), (&*name).into());
    drop(login);
    device.wait("chats", |sim| {
        page(sim) == Page::Chats && sim.app.global::<Chat>().get_loaded()
    });
    let id = |name: &str| UserId::parse(format!("@{name}:p4m.test")).unwrap();
    let own = id(&name);
    let client = peer.matrix.client().unwrap();
    let room = client.start_chat(&own).unwrap();
    device.wait("invitation", |sim| {
        sim.app.global::<Chat>().get_rooms().row_count() == 1
    });
    matrix.join(&room);
    device.wait("us in the room", |sim| {
        let rooms = sim.app.global::<Chat>().get_rooms();
        rooms.row_data(0).is_some_and(|r| !r.invited)
            && client.with_room(&room, |r| r.has_joined(own.as_str())) == Some(true)
    });
    device.sim.tap(200.0, 118.0);

    println!("--- They call with video, we decline: the camera is never on ---");
    peer.matrix.call(&room, true);
    device.wait("ringing", |sim| step(sim) == CallStep::Incoming);
    assert_eq!(state(&device.sim), "ruft mit Video an");
    device.sim.shoot("video-1-incoming");
    pause(&mut device, 1500);
    assert_eq!(starts(&device), 0, "ringing switches the camera on");
    // Nor at the other side, as long as nobody is there to see it.
    assert_eq!(peer.host.camera.starts.load(Relaxed), 0);
    let camera_there = |peer: &Peer| peer.matrix.calls().view().map(|view| view.camera);
    assert_eq!(camera_there(&peer), Some(CameraState::Later));
    tap(&mut device, DECLINE);
    over(&mut device, &peer);
    assert_eq!(starts(&device), 0);
    assert_eq!(peer.host.camera.starts.load(Relaxed), 0);

    println!("--- They call with video, we accept without the camera ---");
    peer.matrix.call(&room, true);
    device.wait("ringing", |sim| step(sim) == CallStep::Incoming);
    let start = Instant::now();
    tap(&mut device, ACCEPT);
    talk(&mut device, &peer);
    we_see(&mut device);
    println!("sound and their pictures after {:?}", start.elapsed());
    device.sim.shoot("video-2-only-theirs");
    assert!(picture(&device));
    assert_eq!((camera(&device), starts(&device)), (CallCamera::Off, 0));

    println!("--- On and off during the call, on both sides ---");
    for count in 1..=3 {
        tap(&mut device, CAMERA);
        they_see(&mut device, &peer);
        assert_eq!((camera(&device), starts(&device)), (CallCamera::On, count));
        switch_off(&mut device);
        let theirs = || peer.matrix.calls().view().and_then(|view| view.shown);
        device.wait("no picture there", |_| {
            theirs().is_none_or(|shown| !shown.picture)
        });
    }
    peer.matrix.camera(false);
    device.wait("their name", |sim| !sim.app.global::<Call>().get_picture());
    device.sim.shoot("video-3-no-camera");
    peer.matrix.camera(true);
    device.wait("their picture", |sim| {
        sim.app.global::<Call>().get_picture()
    });
    we_see(&mut device);

    println!("--- Not enough time: we send fewer pictures, and more again later ---");
    tap(&mut device, CAMERA);
    they_see(&mut device, &peer);
    let host = device.host.clone();
    let rate = || host.camera.rate.load(Relaxed);
    assert_eq!(rate(), 15);
    host.busy.store(true, Relaxed);
    device.wait("the least", |_| rate() == 5);
    host.busy.store(false, Relaxed);
    they_see(&mut device, &peer);
    device.wait("more again", |_| rate() == 10);
    switch_off(&mut device);

    println!(
        "--- The chats are on the screen: no pictures, but the camera shows that it is on ---"
    );
    tap(&mut device, CAMERA);
    they_see(&mut device, &peer);
    tap(&mut device, SHRINK_VIDEO);
    pause(&mut device, 1000);
    let seen = device.host.seen.load(Relaxed);
    pause(&mut device, 1000);
    assert_eq!(device.host.seen.load(Relaxed), seen);
    assert_eq!(camera(&device), CallCamera::On);
    device.sim.shoot("video-4-small");
    they_see(&mut device, &peer);
    tap(&mut device, BADGE);
    we_see(&mut device);
    hang_up(&mut device);
    is_dark(&mut device, "hung up");
    over(&mut device, &peer);

    println!("--- We call with video, they accept with video and hang up ---");
    let before = starts(&device);
    tap(&mut device, VIDEO);
    device.wait("ringing there", |_| peer.phase() == Some(Phase::Incoming));
    assert!(peer.matrix.calls().view().unwrap().with_video);
    device.sim.shoot("video-5-later");
    assert_eq!(camera(&device), CallCamera::Later);
    assert_eq!(starts(&device), before, "nobody is there yet");
    peer.matrix.accept_call(true);
    talk(&mut device, &peer);
    we_see(&mut device);
    they_see(&mut device, &peer);
    device.sim.shoot("video-6-both");
    peer.matrix.hang_up();
    device.wait("their leaving", |sim| state(sim) == "Gespräch beendet");
    is_dark(&mut device, "they hung up");
    over(&mut device, &peer);

    println!("--- The camera is broken ---");
    device.host.camera.broken.store(true, Relaxed);
    peer.matrix.call(&room, false);
    device.wait("ringing", |sim| step(sim) == CallStep::Incoming);
    tap(&mut device, ACCEPT_VIDEO);
    device.wait("the message", |sim| {
        sim.app.global::<Call>().get_news() == "Die Kamera funktioniert nicht"
    });
    talk(&mut device, &peer);
    assert_eq!(camera(&device), CallCamera::Off);
    device.host.camera.broken.store(false, Relaxed);
    tap(&mut device, CAMERA);
    they_see(&mut device, &peer);
    hang_up(&mut device);
    is_dark(&mut device, "hung up");
    over(&mut device, &peer);

    println!("--- Hanging up while the video starts, at different times ---");
    for wait in [0, 50, 150, 300, 600, 1000] {
        peer.matrix.call(&room, true);
        device.wait("ringing", |sim| step(sim) == CallStep::Incoming);
        tap(&mut device, ACCEPT_VIDEO);
        device.wait("the call", |sim| step(sim) != CallStep::Incoming);
        pause(&mut device, wait);
        hang_up(&mut device);
        is_dark(&mut device, "hung up at once");
        pause(&mut device, 500);
        assert!(!is_on(&device), "on again after the end");
        over(&mut device, &peer);
    }
    // The server allows only one change of the leave events per second.
    pause(&mut device, 5000);

    println!("--- Ten in a row ---");
    for _ in 0..10 {
        tap(&mut device, VIDEO);
        device.wait("ringing there", |_| peer.phase() == Some(Phase::Incoming));
        peer.matrix.accept_call(true);
        we_see(&mut device);
        they_see(&mut device, &peer);
        hang_up(&mut device);
        is_dark(&mut device, "hung up");
        over(&mut device, &peer);
    }

    println!("--- A group: whoever speaks is shown ---");
    let group = group(&peer, &[own.clone(), id(&ben)]);
    device.wait("two chats", |sim| {
        sim.app.global::<Chat>().get_rooms().row_count() == 2
    });
    let other = second.matrix.client().unwrap();
    device.wait("invitation there", |_| {
        other.with_room(&group, |_| ()).is_some()
    });
    matrix.join(&group);
    second.matrix.join(&group);
    device.wait("all three", |_| {
        let all = [&own, &id(&ben)];
        client.with_room(&group, |r| all.iter().all(|u| r.has_joined(u.as_str()))) == Some(true)
    });
    peer.matrix.call(&group, true);
    device.wait("the first one", |_| peer.phase() == Some(Phase::Waiting));
    assert_eq!(camera_there(&peer), Some(CameraState::Later));
    second.matrix.call(&group, true);
    matrix.call(&group, false);
    device.wait("all in the call", |sim| {
        let others = matrix.calls().view().map(|view| view.others.len());
        step(sim) == CallStep::Talking && others == Some(2)
    });
    let shown = |sim: &p4m_sim::Sim| String::from(sim.app.global::<Call>().get_name());
    for _ in 0..2 {
        for (speaks, silent, name) in [(&peer, &second, &anna), (&second, &peer, &ben)] {
            silent.matrix.mute(true);
            speaks.matrix.mute(false);
            device.wait("the one who speaks", |sim| {
                shown(sim) == *name && sim.app.global::<Call>().get_picture()
            });
            we_see(&mut device);
        }
    }
    device.sim.shoot("video-7-group");
    // Whoever leaves takes the picture along, and the other one comes.
    second.matrix.hang_up();
    device.wait("the other one", |sim| shown(sim) == anna);
    we_see(&mut device);
    // Everybody has left, and somebody comes back: nobody sees us by surprise.
    matrix.camera(true);
    they_see(&mut device, &peer);
    peer.matrix.hang_up();
    device.wait("nobody", |sim| step(sim) == CallStep::Waiting);
    is_dark(&mut device, "alone in the call");
    let before = starts(&device);
    device.wait("the end there", |_| {
        matches!(peer.phase(), None | Some(Phase::Over(_)))
    });
    pause(&mut device, 3000);
    peer.matrix.call(&group, true);
    we_see(&mut device);
    assert_eq!(
        (camera(&device), starts(&device)),
        (CallCamera::Off, before)
    );

    println!("--- The login ends during a video call ---");
    matrix.camera(true);
    they_see(&mut device, &peer);
    matrix.logout();
    device.wait("login page", |sim| page(sim) == Page::Login);
    assert!(!is_on(&device));
}
