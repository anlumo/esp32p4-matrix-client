//! What the tests of the whole app share.
#![allow(dead_code)]

pub mod calls;
pub mod gate;

use p4m_core::channel::{channel, Receiver};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use p4m_app::matrix::{Matrix, Update};
use p4m_app::ui::Ui;
use p4m_client::client::Client;
use p4m_core::kv::{Kv, MemoryFlash};
use p4m_sim::host::PcHost;
use p4m_sim::Sim;
use p4m_ui::slint::{ComponentHandle, Model};
use p4m_ui::{Chat, Nav, Page};

pub struct Device {
    pub sim: Sim,
    pub ui: Rc<Ui>,
    pub updates: Receiver<Update>,
    pub host: Arc<PcHost>,
}

impl Device {
    pub fn wait(&mut self, what: &str, mut done: impl FnMut(&Sim) -> bool) {
        let start = Instant::now();
        while !done(&self.sim) {
            assert!(start.elapsed() < Duration::from_secs(20), "no {what}");
            if let Ok(update) = self.updates.recv_timeout(Duration::from_millis(20)) {
                self.ui.update(update);
            }
            self.step();
        }
    }

    /// Like the firmware, which draws nothing during the sleep.
    fn step(&mut self) {
        if self.ui.is_asleep() {
            p4m_ui::slint::platform::update_timers_and_animations();
        } else {
            self.sim.update();
        }
    }

    /// Take in what comes for so long.
    pub fn run(&mut self, time: Duration) {
        let start = Instant::now();
        while start.elapsed() < time {
            if let Ok(update) = self.updates.recv_timeout(Duration::from_millis(20)) {
                self.ui.update(update);
            }
            self.step();
        }
    }
}

pub fn data(file: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testserver/data");
    std::fs::read_to_string(path.join(file)).expect("start testserver/up.sh first")
}

pub fn password(user: &str) -> String {
    let accounts = data("accounts");
    let mut accounts = accounts.lines().filter_map(|l| l.split_once(' '));
    accounts.find(|(name, _)| *name == user).unwrap().1.into()
}

pub fn texts(sim: &Sim) -> Vec<String> {
    let messages = sim.app.global::<Chat>().get_messages();
    messages.iter().map(|m| m.text.into()).collect()
}

pub fn notes(sim: &Sim) -> Vec<String> {
    let messages = sim.app.global::<Chat>().get_messages();
    messages.iter().map(|m| m.note.into()).collect()
}

pub fn server() -> String {
    let env = data("env");
    let host = env.lines().find_map(|l| l.strip_prefix("HOST_IP="));
    format!("http://{}:18008", host.unwrap())
}

pub fn store() -> Arc<Kv> {
    Arc::new(Kv::open(Box::new(MemoryFlash::new(8 << 20))).unwrap())
}

/// Somebody else, without screens.
pub fn person(user: &str, password: &str) -> Client {
    let http = p4m_client::pc::http();
    let client = Client::login(http, store(), &server(), user, password, "live test").unwrap();
    client.sync(Duration::ZERO).unwrap();
    client
}

/// A new account without an identity; the name is the password too.
pub fn new_account(name: &str) -> String {
    let millis = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis();
    let name = format!("{name}{millis}");
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testserver");
    let register = std::process::Command::new("docker")
        .current_dir(dir)
        .args(["compose", "--env-file", "data/env", "exec", "-T", "synapse"])
        .args(["register_new_matrix_user", "-u", &name, "-p", &name])
        .args(["--no-admin", "-c", "/data/homeserver.yaml"])
        .arg("http://localhost:8008")
        .output()
        .unwrap();
    assert!(register.status.success(), "{register:?}");
    name
}

pub fn page(sim: &Sim) -> Page {
    sim.app.global::<Nav>().get_page()
}

/// The app with its storage; `show_wifi` is what the WiFi buttons do.
pub fn device(show_wifi: impl Fn() + 'static) -> (Device, Matrix, Arc<Kv>) {
    device_as(500, 660, show_wifi)
}

/// The same with a voice of so many Hz, which expects another one in calls.
pub fn device_as(
    voice: u32,
    other: u32,
    show_wifi: impl Fn() + 'static,
) -> (Device, Matrix, Arc<Kv>) {
    let shots = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/shots");
    let sim = Sim::new(&shots);
    let kv = store();
    let (tx, updates) = channel();
    let host = PcHost::new(tx, voice, other);
    let matrix = Matrix::start(host.clone(), kv.clone(), "live test board".into());
    let ui = Ui::new(&sim.app, matrix.clone(), show_wifi);
    matrix.network_is_up();
    ui.proceed();
    let mut device = Device {
        sim,
        ui,
        updates,
        host,
    };
    device.sim.update();
    (device, matrix, kv)
}
