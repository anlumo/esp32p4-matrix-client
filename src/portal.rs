//! Web server of the setup network. What it answers is in `p4m_core::portal`.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use log::{info, warn};
use p4m_core::portal::{Content, Status, answer, is_complete};
use p4m_core::wifi::Network;

use crate::settings::WifiLogin;
use crate::wifi::{Command, Wifi, setup_used};

static CONTENT: Mutex<Content> = Mutex::new(Content {
    status: Status::Waiting,
    networks: Vec::new(),
    last: String::new(),
});
/// Counts starts and stops; a server ends when the number is no longer its own.
static GENERATION: AtomicU32 = AtomicU32::new(0);

const MAX_REQUEST: usize = 16 * 1024;

pub fn set_status(status: Status) {
    CONTENT.lock().unwrap().status = status;
}

/// The strongest first.
pub fn set_networks(networks: Vec<Network>) {
    CONTENT.lock().unwrap().networks = networks;
}

pub fn start(wifi: Wifi) {
    set_status(Status::Waiting);
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    std::thread::Builder::new()
        .name("portal".into())
        .stack_size(12 * 1024)
        .spawn(move || {
            if let Err(e) = serve(generation, &wifi) {
                warn!("setup page: {e}");
            }
        })
        .expect("start the setup page");
}

pub fn stop() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

fn serve(generation: u32, wifi: &Wifi) -> std::io::Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", 80))?;
    listener.set_nonblocking(true)?;
    info!("setup page: http://192.168.71.1/");
    while GENERATION.load(Ordering::Relaxed) == generation {
        match listener.accept() {
            Ok((stream, _)) => {
                if let Err(e) = handle(stream, wifi) {
                    warn!("setup page: {e}");
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn handle(mut stream: TcpStream, wifi: &Wifi) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut request = Vec::new();
    let mut buffer = [0; 1024];
    while !is_complete(&request) {
        let n = stream.read(&mut buffer)?;
        if n == 0 || request.len() > MAX_REQUEST || Instant::now() > deadline {
            return Ok(());
        }
        request.extend_from_slice(&buffer[..n]);
    }
    setup_used();
    let content = CONTENT.lock().unwrap().clone();
    let (response, join) = answer(&request, &content);
    if let Some(join) = join {
        info!("setup page: join {}", join.ssid);
        // The page shows this until the WiFi task reports.
        set_status(Status::Connecting(join.ssid.clone()));
        CONTENT.lock().unwrap().last = join.ssid.clone();
        wifi.send(Command::Join(WifiLogin {
            ssid: join.ssid,
            password: join.password,
        }));
    }
    stream.write_all(response.as_bytes())
}
