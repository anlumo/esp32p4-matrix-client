//! The power goes while messages are on their way out. Afterwards they are in the
//! chat as failed ones, and the user sends them again or removes them.
//!
//!   ../testserver/up.sh
//!   cargo test -p p4m-sim --test unsent -- --ignored

mod common;

use p4m_core::channel::channel;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{new_account, person, server, texts, Device};
use http::{Request, Response};
use p4m_app::calls::{self, Camera, Hearing, Player, Speaking};
use p4m_app::matrix::{Host, Matrix, Update};
use p4m_app::ui::Ui;
use p4m_client::api::Http;
use p4m_client::client::Client;
use p4m_client::room::Body;
use p4m_core::kv::{Kv, MemoryFlash};
use p4m_livekit::crypt::Codec;
use p4m_livekit::run::Net;
use p4m_sim::host::PcHost;
use p4m_sim::Sim;
use p4m_ui::slint::{ComponentHandle, Model};
use p4m_ui::{Chat, Page};
use ruma::UserId;

/// A network that swallows messages while it is `stuck`.
struct Gate {
    http: Arc<dyn Http>,
    stuck: AtomicBool,
    waiting: AtomicUsize,
}

impl Http for Gate {
    fn send(
        &self,
        request: Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<Response<Vec<u8>>, String> {
        if request.uri().path().contains("/send/m.room.") {
            self.waiting.fetch_add(1, Ordering::SeqCst);
            while self.stuck.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        self.http.send(request, timeout)
    }
}

struct GateHost(Arc<PcHost>, Arc<Gate>);

impl Host for GateHost {
    fn http(&self) -> Arc<dyn Http> {
        self.1.clone()
    }
    fn spawn(&self, name: &'static str, work: Box<dyn FnOnce() + Send>) {
        self.0.spawn(name, work);
    }
    fn report(&self, update: Update) {
        self.0.report(update);
    }
    fn net(&self) -> Arc<dyn Net> {
        self.0.net()
    }
    fn converse(&self, hearing: Hearing, speaking: Speaking) {
        self.0.converse(hearing, speaking);
    }
    fn camera(
        &self,
        send: Box<dyn FnMut(calls::Picture) + Send>,
    ) -> Result<Box<dyn Camera>, String> {
        self.0.camera(send)
    }
    fn plays(&self, codec: Codec) -> bool {
        self.0.plays(codec)
    }
    fn player(&self, want_key_frame: Box<dyn FnMut() + Send>) -> Option<Box<dyn Player>> {
        self.0.player(want_key_frame)
    }
    fn is_late(&self) -> bool {
        self.0.is_late()
    }
    fn ring(&self, on: bool) {
        self.0.ring(on);
    }
}

/// Switch the device on with this flash.
fn start(sim: Sim, flash: &MemoryFlash) -> (Device, Matrix, Arc<Gate>) {
    let kv = Arc::new(Kv::open(Box::new(flash.clone())).unwrap());
    let (tx, updates) = channel();
    let host = PcHost::new(tx, 500, 660);
    let gate = Arc::new(Gate {
        http: p4m_client::pc::http(),
        stuck: Default::default(),
        waiting: Default::default(),
    });
    let gate_host = Arc::new(GateHost(host.clone(), gate.clone()));
    let matrix = Matrix::start(gate_host, kv, "unsent test".into());
    let ui = Ui::new(&sim.app, matrix.clone(), || {});
    matrix.network_is_up();
    ui.proceed();
    let device = Device {
        sim,
        ui,
        updates,
        host,
    };
    (device, matrix, gate)
}

fn failed(sim: &Sim) -> Vec<String> {
    let rows = sim.app.global::<Chat>().get_messages();
    let failed = rows.iter().filter(|m| m.failed);
    failed.map(|m| m.text.into()).collect()
}

fn read_by(client: &Client, room: &ruma::RoomId) -> Vec<String> {
    let texts = client.with_room(room, |r| {
        let texts = r.messages().iter().map(|m| match &m.body {
            Body::Text(text) => text.clone(),
            other => format!("{other:?}"),
        });
        texts.collect()
    });
    texts.unwrap_or_default()
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn unsent_messages_after_a_power_cut() {
    let (user, friend) = (new_account("unsent"), new_account("friend"));
    let anna = person(&friend, &friend);
    let shots = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/shots");
    let flash = MemoryFlash::new(8 << 20);
    let (mut device, matrix, gate) = start(Sim::new(&shots), &flash);
    matrix.login(server(), user.clone(), user.clone());
    let loaded = |sim: &Sim| sim.app.global::<Chat>().get_loaded();
    device.wait("chats", loaded);

    let room = anna
        .start_chat(&UserId::parse(format!("@{user}:p4m.test")).unwrap())
        .unwrap();
    device.wait("invitation", |sim| {
        sim.app.global::<Chat>().get_rooms().row_count() == 1
    });
    matrix.join(&room);
    device.wait("room", |sim| {
        let rooms = sim.app.global::<Chat>().get_rooms();
        rooms.iter().any(|r| !r.invited)
    });
    device.sim.tap(200.0, 76.0 + 42.0);
    anna.sync(Duration::ZERO).unwrap();
    anna.send_text(&room, "Wann kommst du?").unwrap();
    device.wait("question", |sim| texts(sim) == ["Wann kommst du?"]);

    // --- The first one hangs in the network, the others wait behind it ---
    gate.stuck.store(true, Ordering::SeqCst);
    let ours = [
        "Um acht",
        "Ich bringe Wein mit",
        "Doch nicht",
        "Und den Käse, den ich gestern auf dem Markt gekauft habe, bringe ich auch mit",
    ];
    device.sim.tap(800.0, 680.0);
    for text in ours {
        device.sim.type_text(text);
        device.sim.accept();
        // They are sorted by time.
        std::thread::sleep(Duration::from_millis(2));
    }
    device.wait("request", |_| gate.waiting.load(Ordering::SeqCst) > 0);
    // Sent by the user is stored, whatever the network does.
    let stored = |flash: &MemoryFlash| {
        let kv = Kv::open(Box::new(flash.copy())).unwrap();
        kv.scan("outbox").len()
    };
    let start_of_wait = Instant::now();
    while stored(&flash) < ours.len() {
        assert!(start_of_wait.elapsed() < Duration::from_secs(1));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(gate.waiting.load(Ordering::SeqCst), 1);

    // --- The power goes and comes back ---
    let flash = flash.copy();
    let Device { mut sim, .. } = device;
    sim.restart();
    let (mut device, _matrix, _) = start(sim, &flash);
    device.wait("chats", loaded);
    assert_eq!(common::page(&device.sim), Page::Chats);
    // Something new has come in the meantime.
    anna.send_text(&room, "Hallo?").unwrap();
    device.sim.tap(200.0, 76.0 + 42.0);
    device.wait("all messages", |sim| texts(sim).len() == 6);
    let all = [
        "Wann kommst du?",
        "Hallo?",
        ours[0],
        ours[1],
        ours[2],
        ours[3],
    ];
    assert_eq!(texts(&device.sim), all);
    assert_eq!(failed(&device.sim), ours);
    device.sim.shoot("unsent-1-after-restart");

    // --- Touch: "Löschen" of the third, "Erneut senden" of the last ---
    let (dropped, last) = BUTTONS;
    device.sim.tap(dropped.0, dropped.1);
    device.sim.shoot("unsent-2-removed");
    assert_eq!(failed(&device.sim), [ours[0], ours[1], ours[3]]);
    device.sim.tap(last.0, last.1);
    device.wait("sent message", |sim| failed(sim) == [ours[0], ours[1]]);
    assert_eq!(
        texts(&device.sim),
        ["Wann kommst du?", "Hallo?", ours[0], ours[1], ours[3]]
    );
    device.wait("its state", |sim| {
        let rows = sim.app.global::<Chat>().get_messages();
        rows.iter().all(|m| !m.note.contains("wird"))
    });
    device.sim.shoot("unsent-3-sent-again");

    // --- What was removed and what was sent does not come back ---
    let deadline = Instant::now() + Duration::from_secs(5);
    while stored(&flash) != 2 {
        assert!(Instant::now() < deadline, "{} stored", stored(&flash));
        std::thread::sleep(Duration::from_millis(20));
    }
    let flash = flash.copy();
    let Device { mut sim, .. } = device;
    sim.restart();
    let (mut device, matrix, _) = start(sim, &flash);
    device.wait("chats", loaded);
    device.sim.tap(200.0, 76.0 + 42.0);
    device.wait("all messages", |sim| texts(sim).len() == 5);
    assert_eq!(failed(&device.sim), [ours[0], ours[1]]);
    assert_eq!(
        texts(&device.sim).iter().filter(|t| *t == ours[3]).count(),
        1
    );
    let rows = device.sim.app.global::<Chat>().get_messages();
    for row in rows.iter().filter(|m| m.failed) {
        device
            .sim
            .app
            .global::<Chat>()
            .invoke_retry(row.transaction);
    }
    device.wait("nothing failed", |sim| failed(sim).is_empty());

    let end = Instant::now() + Duration::from_secs(10);
    while read_by(&anna, &room).len() < 5 {
        assert!(Instant::now() < end, "{:?}", read_by(&anna, &room));
        anna.sync(Duration::from_millis(500)).unwrap();
    }
    let read = read_by(&anna, &room);
    assert_eq!(
        read,
        ["Wann kommst du?", "Hallo?", ours[3], ours[0], ours[1]]
    );
    matrix.client().unwrap().logout().unwrap();
    anna.logout().unwrap();
}

/// "Löschen" of the last but one and "Erneut senden" of the last message, as in
/// target/shots/unsent-1 and -2.
const BUTTONS: ((f32, f32), (f32, f32)) = ((1170.0, 400.0), (1000.0, 600.0));
