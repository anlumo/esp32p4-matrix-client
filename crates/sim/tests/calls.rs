//! Two of our own apps call each other over the test server: one with screens, one
//! without. What can go wrong in a call is easier to bring about here than with a browser.
//!
//!   ../testserver/up.sh
//!   cargo test -p p4m-sim --test calls -- --ignored

mod common;

use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{device_as, new_account, page, server, store, Device};
use p4m_app::calls::{Ending, Phase};
use p4m_app::matrix::{Matrix, Update};
use p4m_sim::host::PcHost;
use p4m_sim::Sim;
use p4m_ui::slint::{ComponentHandle, Model};
use p4m_ui::{Call, CallStep, Chat, DoNotDisturb, Login, Page};
use ruma::{OwnedRoomId, UserId};

/// An app without screens.
struct Peer {
    matrix: Matrix,
    host: Arc<PcHost>,
    updates: Receiver<Update>,
}

impl Peer {
    fn new(name: &str) -> Self {
        let (updates, inbox) = channel();
        let host = PcHost::new(updates, 660, 500);
        let matrix = Matrix::start(host.clone(), store(), "peer".into());
        matrix.login(server(), name.into(), name.into());
        let peer = Self {
            matrix,
            host,
            updates: inbox,
        };
        let end = Instant::now() + Duration::from_secs(20);
        while let Ok(update) = peer.updates.recv_timeout(end - Instant::now()) {
            if matches!(update, Update::Loaded) {
                return peer;
            }
        }
        panic!("no login");
    }

    fn phase(&self) -> Option<Phase> {
        while self.updates.try_recv().is_ok() {}
        self.matrix.calls().view().map(|view| view.phase)
    }
}

fn step(sim: &Sim) -> CallStep {
    sim.app.global::<Call>().get_step()
}

fn state(sim: &Sim) -> String {
    sim.app.global::<Call>().get_state().into()
}

const ACCEPT: (f32, f32) = (640.0 + 170.0, 582.0);
const DECLINE: (f32, f32) = (640.0 - 170.0, 582.0);
const HANG_UP: (f32, f32) = (640.0, 630.0);
const MUTE: (f32, f32) = (150.0, 630.0);
const SHRINK: (f32, f32) = (50.0, 46.0);
const BADGE: (f32, f32) = (180.0, 38.0);
const PHONE: (f32, f32) = (1212.0, 38.0);

fn tap(device: &mut Device, (x, y): (f32, f32)) {
    device.sim.tap(x, y);
}

/// Both hear each other.
fn talk(device: &mut Device, peer: &Peer) {
    device.wait("talking", |sim| step(sim) == CallStep::Talking);
    device.wait("talking at the other side", |_| {
        peer.phase() == Some(Phase::Talking)
    });
    let host = device.host.clone();
    device.wait("their voice", |_| host.hears());
    device.wait("our voice", |_| peer.host.hears());
}

/// Hang up; the screen is free right after that.
fn hang_up(device: &mut Device) {
    let start = Instant::now();
    tap(device, HANG_UP);
    device.wait("free screen", |sim| step(sim) == CallStep::None);
    assert!(start.elapsed() < Duration::from_millis(300));
}

fn over(device: &mut Device, peer: &Peer) {
    device.wait("end", |sim| step(sim) == CallStep::None);
    device.wait("end at the other side", |_| {
        matches!(peer.phase(), None | Some(Phase::Over(_)))
    });
    let client = peer.matrix.client().unwrap();
    let room = device.sim.app.global::<Chat>().get_room();
    let room = OwnedRoomId::try_from(room.as_str()).unwrap();
    device.wait("empty call", |_| {
        client.with_room(&room, |r| r.call_members().count()) == Some(0)
    });
    // And here, because the first one in a call makes it ring.
    device.wait("empty call here", |sim| {
        sim.app.global::<Call>().get_in_room() == 0
    });
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn calls() {
    p4m_sim::host::start_log();
    let peer = Peer::new(&new_account("anna"));
    let name = new_account("display");
    let (mut device, matrix, _) = device_as(500, 660, || {});
    let login = device.sim.app.global::<Login>();
    login.invoke_login(server().into(), (&*name).into(), (&*name).into());
    drop(login);
    device.wait("chats", |sim| {
        page(sim) == Page::Chats && sim.app.global::<Chat>().get_loaded()
    });
    let own = UserId::parse(format!("@{name}:p4m.test")).unwrap();
    let room = peer.matrix.client().unwrap().start_chat(&own).unwrap();
    device.wait("invitation", |sim| {
        sim.app.global::<Chat>().get_rooms().row_count() == 1
    });
    matrix.join(&room);
    device.wait("room", |sim| {
        let rooms = sim.app.global::<Chat>().get_rooms();
        rooms.row_data(0).is_some_and(|r| !r.invited)
    });
    device.sim.tap(200.0, 118.0);
    let client = peer.matrix.client().unwrap();
    device.wait("us in the room", |_| {
        client.with_room(&room, |r| r.has_joined(own.as_str())) == Some(true)
    });

    println!("--- They call, we decline ---");
    peer.matrix.call(&room);
    device.wait("ringing", |sim| step(sim) == CallStep::Incoming);
    assert!(device.host.rings.load(Ordering::Relaxed));
    device.sim.shoot("call-1-incoming");
    assert_eq!(peer.phase(), Some(Phase::Calling));
    tap(&mut device, DECLINE);
    device.wait("free screen", |sim| step(sim) == CallStep::None);
    assert!(!device.host.rings.load(Ordering::Relaxed));
    device.wait("declining", |_| {
        peer.phase() == Some(Phase::Over(Ending::Declined))
    });
    over(&mut device, &peer);

    println!("--- They call and give up ---");
    peer.matrix.call(&room);
    device.wait("ringing", |sim| step(sim) == CallStep::Incoming);
    peer.matrix.hang_up();
    device.wait("missed call", |sim| state(sim) == "Anruf verpasst");
    assert!(!device.host.rings.load(Ordering::Relaxed));
    device.sim.shoot("call-2-missed");
    device.sim.tap(640.0, 300.0);
    over(&mut device, &peer);

    println!("--- They call, we accept, talk and hang up ---");
    peer.matrix.call(&room);
    device.wait("ringing", |sim| step(sim) == CallStep::Incoming);
    let start = Instant::now();
    tap(&mut device, ACCEPT);
    talk(&mut device, &peer);
    println!("both hear each other after {:?}", start.elapsed());
    device.sim.shoot("call-3-talking");

    // Muted, they hear nothing, and then again.
    tap(&mut device, MUTE);
    device.sim.shoot("call-4-muted");
    device.wait("silence", |_| !peer.host.hears());
    tap(&mut device, MUTE);
    device.wait("our voice", |_| peer.host.hears());

    // The chat can be used in the meantime.
    tap(&mut device, SHRINK);
    device.sim.shoot("call-5-small");
    device.sim.tap(800.0, 680.0);
    device.sim.type_text("Ich höre dich gut");
    device.sim.accept();
    device.wait("message", |sim| common::texts(sim) == ["Ich höre dich gut"]);
    tap(&mut device, BADGE);
    assert!(device.sim.app.global::<Call>().get_open());
    hang_up(&mut device);
    device.wait("our leaving", |_| {
        peer.phase() == Some(Phase::Over(Ending::Left))
    });
    over(&mut device, &peer);

    println!("--- We call, they accept, talk and hang up ---");
    tap(&mut device, PHONE);
    device.wait("calling", |sim| step(sim) == CallStep::Calling);
    device.sim.shoot("call-6-calling");
    device.wait("ringing there", |_| peer.phase() == Some(Phase::Incoming));
    peer.matrix.accept_call();
    talk(&mut device, &peer);
    peer.matrix.hang_up();
    device.wait("their leaving", |sim| state(sim) == "Gespräch beendet");
    device.sim.shoot("call-7-over");
    over(&mut device, &peer);

    println!("--- \"Do not disturb\": nothing rings, but the chat shows the call ---");
    device.sim.app.global::<DoNotDisturb>().set_on(true);
    peer.matrix.call(&room);
    device.wait("their call in the chat", |sim| {
        sim.app.global::<Call>().get_in_room() == 1
    });
    let end = Instant::now() + Duration::from_secs(2);
    device.wait("a moment", |_| Instant::now() >= end);
    assert_eq!(step(&device.sim), CallStep::None);
    assert!(!device.host.rings.load(Ordering::Relaxed));
    assert_eq!(peer.phase(), Some(Phase::Calling));
    device.sim.shoot("call-8-quiet");
    // Switched off while it still rings there, it rings here too, and the other way round.
    device.sim.app.global::<DoNotDisturb>().set_on(false);
    device.wait("ringing", |sim| step(sim) == CallStep::Incoming);
    assert!(device.host.rings.load(Ordering::Relaxed));
    device.sim.app.global::<DoNotDisturb>().set_on(true);
    device.wait("quiet", |sim| step(sim) == CallStep::None);
    assert!(!device.host.rings.load(Ordering::Relaxed));
    assert_eq!(peer.phase(), Some(Phase::Calling), "nothing was declined");
    tap(&mut device, PHONE);
    talk(&mut device, &peer);
    hang_up(&mut device);
    over(&mut device, &peer);
    device.sim.app.global::<DoNotDisturb>().set_on(false);

    println!("--- We call and they decline ---");
    tap(&mut device, PHONE);
    device.wait("ringing there", |_| peer.phase() == Some(Phase::Incoming));
    peer.matrix.decline_call();
    device.wait("their declining", |sim| state(sim) == "Anruf abgelehnt");
    over(&mut device, &peer);

    println!("--- Hanging up while it still connects, at different times ---");
    for wait in [0, 30, 100, 200, 400, 800] {
        tap(&mut device, PHONE);
        device.wait("call", |sim| step(sim) != CallStep::None);
        let end = Instant::now() + Duration::from_millis(wait);
        device.wait("a moment", |_| Instant::now() >= end);
        hang_up(&mut device);
        // Whatever still arrives there must not go on ringing.
        device.wait("no ringing there", |_| {
            matches!(peer.phase(), None | Some(Phase::Over(_)))
        });
        over(&mut device, &peer);
    }

    // The last ones may still be about to join, and the server allows only one change of
    // the leave events per second.
    let end = Instant::now() + Duration::from_secs(5);
    device.wait("a moment", |_| Instant::now() >= end);

    println!("--- Both call at once ---");
    for _ in 0..3 {
        peer.matrix.call(&room);
        tap(&mut device, PHONE);
        talk(&mut device, &peer);
        assert!(!device.host.rings.load(Ordering::Relaxed));
        hang_up(&mut device);
        over(&mut device, &peer);
    }

    println!("--- Hang up and call again at once ---");
    tap(&mut device, PHONE);
    device.wait("ringing there", |_| peer.phase() == Some(Phase::Incoming));
    hang_up(&mut device);
    tap(&mut device, PHONE);
    // It can still be the first one that rings there. That is over after accepting it, and
    // then the second one rings.
    device.wait("accepting", |sim| {
        if peer.phase() == Some(Phase::Incoming) {
            peer.matrix.accept_call();
        }
        step(sim) == CallStep::Talking && peer.phase() == Some(Phase::Talking)
    });
    talk(&mut device, &peer);

    println!("--- The login ends during a call ---");
    matrix.logout();
    device.wait("login page", |sim| page(sim) == Page::Login);
    assert_eq!(step(&device.sim), CallStep::None);
    device.wait("our leaving", |_| {
        matches!(peer.phase(), None | Some(Phase::Over(Ending::Left)))
    });
}
