//! The app with a network that the test can hold up.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use http::{Request, Response};
use p4m_app::calls::{self, Camera, Hearing, Late, Player, Speaking};
use p4m_app::matrix::{Host, Matrix, Update};
use p4m_app::ui::Ui;
use p4m_client::api::Http;
use p4m_core::channel::channel;
use p4m_core::kv::{Kv, MemoryFlash};
use p4m_livekit::crypt::Codec;
use p4m_livekit::run::Net;
use p4m_sim::host::PcHost;
use p4m_sim::Sim;

use super::Device;

/// A network that swallows messages while it is `stuck`, and refuses them while it is
/// `broken`. Everything else goes through.
pub struct Gate {
    http: Arc<dyn Http>,
    pub stuck: AtomicBool,
    pub broken: AtomicBool,
    pub waiting: AtomicUsize,
}

impl Http for Gate {
    fn send(
        &self,
        request: Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<Response<Vec<u8>>, String> {
        let path = request.uri().path();
        if path.contains("/send/m.room.") || path.contains("/redact/") {
            self.waiting.fetch_add(1, Ordering::SeqCst);
            while self.stuck.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(20));
            }
            if self.broken.load(Ordering::SeqCst) {
                return Err("the test has broken the network".into());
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
    fn late(&self) -> Late {
        self.0.late()
    }
    fn ring(&self, on: bool) {
        self.0.ring(on);
    }
}

/// Switch the device on with this flash.
pub fn start(sim: Sim, flash: &MemoryFlash) -> (Device, Matrix, Arc<Gate>) {
    let kv = Arc::new(Kv::open(Box::new(flash.clone())).unwrap());
    let (tx, updates) = channel();
    let host = PcHost::new(tx, 500, 660);
    let gate = Arc::new(Gate {
        http: p4m_client::pc::http(),
        stuck: Default::default(),
        broken: Default::default(),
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
