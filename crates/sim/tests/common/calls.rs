//! Two of our own apps in a call: one with screens, one without.

use p4m_core::channel::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use p4m_app::calls::Phase;
use p4m_app::matrix::{Matrix, Update};
use p4m_sim::host::PcHost;
use p4m_sim::Sim;
use p4m_ui::slint::ComponentHandle;
use p4m_ui::{Call, CallStep, Chat};
use ruma::OwnedRoomId;

use super::{server, store, Device};

/// An app without screens.
pub struct Peer {
    pub matrix: Matrix,
    pub host: Arc<PcHost>,
    pub updates: Receiver<Update>,
}

impl Peer {
    pub fn new(name: &str) -> Self {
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

    pub fn phase(&self) -> Option<Phase> {
        while self.updates.try_recv().is_ok() {}
        self.matrix.calls().view().map(|view| view.phase)
    }
}

pub fn step(sim: &Sim) -> CallStep {
    sim.app.global::<Call>().get_step()
}

pub fn state(sim: &Sim) -> String {
    sim.app.global::<Call>().get_state().into()
}

pub const ACCEPT: (f32, f32) = (640.0, 582.0);
pub const ACCEPT_VIDEO: (f32, f32) = (640.0 + 270.0, 582.0);
pub const DECLINE: (f32, f32) = (640.0 - 270.0, 582.0);
pub const CAMERA: (f32, f32) = (350.0, 630.0);
pub const VIDEO: (f32, f32) = (1144.0, 38.0);
pub const HANG_UP: (f32, f32) = (640.0, 630.0);
pub const MUTE: (f32, f32) = (150.0, 630.0);
pub const SHRINK: (f32, f32) = (50.0, 46.0);
/// Next to the videos.
pub const SHRINK_VIDEO: (f32, f32) = (1006.0, 46.0);
pub const BADGE: (f32, f32) = (180.0, 38.0);
pub const PHONE: (f32, f32) = (1212.0, 38.0);

pub fn tap(device: &mut Device, (x, y): (f32, f32)) {
    device.sim.tap(x, y);
}

/// Both hear each other.
pub fn talk(device: &mut Device, peer: &Peer) {
    device.wait("talking", |sim| step(sim) == CallStep::Talking);
    device.wait("talking at the other side", |_| {
        peer.phase() == Some(Phase::Talking)
    });
    let host = device.host.clone();
    device.wait("their voice", |_| host.hears());
    device.wait("our voice", |_| peer.host.hears());
}

/// Hang up; the screen is free right after that.
pub fn hang_up(device: &mut Device) {
    let start = Instant::now();
    tap(device, HANG_UP);
    device.wait("free screen", |sim| step(sim) == CallStep::None);
    assert!(start.elapsed() < Duration::from_millis(300));
}

pub fn over(device: &mut Device, peer: &Peer) {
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
