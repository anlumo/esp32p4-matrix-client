//! Runs a session: one task has it, and one for each socket waits for what arrives. How
//! a connection is opened and a task is started is the business of [`Net`].

use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use log::warn;
use tungstenite::client::IntoClientRequest;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Error, HandshakeError, Message, WebSocket};

use crate::session::{Event, Output, Session, Side};

/// How long a thread waits before it looks whether it is still needed. Also the longest
/// time a message for the websocket has to wait.
const PAUSE: Duration = Duration::from_millis(20);
const CONNECT: Duration = Duration::from_secs(5);

/// A connection for the websocket.
pub trait Stream: Read + Write + Send {
    /// Our address in this network.
    fn local_ip(&self) -> io::Result<IpAddr>;
    /// How long reading waits before it fails with `WouldBlock` or `TimedOut`.
    fn set_patience(&mut self, patience: Duration) -> io::Result<()>;
}

/// What the PC and the board do differently.
pub trait Net: Send + Sync + 'static {
    /// Connect within `timeout`; with `tls`, check that the certificate is good for `host`.
    fn connect(
        &self,
        host: &str,
        port: u16,
        tls: bool,
        timeout: Duration,
    ) -> Result<Box<dyn Stream>, String>;
    fn spawn(&self, task: Kind, work: Box<dyn FnOnce() + Send>);
}

/// The tasks have different needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// WebRTC and encryption: a deep stack, and sound waits for it.
    Session,
    /// The websocket. A TLS handshake is the most it does.
    Websocket,
    /// Hands on what arrives by UDP.
    Udp,
}

type Task = Box<dyn FnOnce(&mut Session, Instant) + Send>;

enum Input {
    /// The websocket is open and these are the addresses of the UDP sockets.
    Opened([Arc<UdpSocket>; 2]),
    Message(Vec<u8>),
    Closed {
        refused: bool,
    },
    Datagram(Side, SocketAddr, Vec<u8>),
    Do(Task),
}

/// The number tells which websocket or pair of sockets it is from.
type Numbered = (u32, Input);

/// A session that runs by itself.
#[derive(Clone)]
pub struct Call(Sender<Numbered>);

impl Call {
    /// `on_event` is called in the thread of the session and should not wait.
    pub fn start(
        net: Arc<dyn Net>,
        session: Session,
        on_event: impl FnMut(&mut Session, Event) + Send + 'static,
    ) -> Self {
        let (inputs, arrived) = channel();
        let sender = inputs.clone();
        let to = net.clone();
        let work = move || run(&net, session, on_event, &sender, &arrived);
        to.spawn(Kind::Session, Box::new(work));
        Self(inputs)
    }

    /// Do something with the session, in its thread. Nothing happens after its end.
    pub fn with(&self, task: impl FnOnce(&mut Session, Instant) + Send + 'static) {
        let _ = self.0.send((0, Input::Do(Box::new(task))));
    }
}

/// Stops its thread when it is dropped.
struct Running(Arc<AtomicBool>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

fn run(
    net: &Arc<dyn Net>,
    mut session: Session,
    mut on_event: impl FnMut(&mut Session, Event),
    inputs: &Sender<Numbered>,
    arrived: &Receiver<Numbered>,
) {
    let mut number = 0;
    // Its thread sends what is left and ends when this is dropped.
    let mut websocket: Option<Sender<Vec<u8>>> = None;
    let mut sockets: Option<([Arc<UdpSocket>; 2], Running)> = None;
    loop {
        while let Some(output) = session.poll(Instant::now()) {
            match output {
                Output::Connect { url, token, fresh } => {
                    number += 1;
                    if fresh {
                        sockets = None;
                    }
                    let old = sockets.as_ref().map(|(s, _)| s.clone());
                    let (sender, messages) = channel();
                    websocket = Some(sender);
                    let inputs = inputs.clone();
                    let to = net.clone();
                    let work = move || {
                        let closed = talk(&*to, &url, &token, old, number, &inputs, &messages);
                        let refused = closed == Err(true);
                        let _ = inputs.send((number, Input::Closed { refused }));
                    };
                    net.spawn(Kind::Websocket, Box::new(work));
                }
                Output::Message(message) => {
                    if let Some(sender) = &websocket {
                        let _ = sender.send(message);
                    }
                }
                Output::Close => {
                    websocket = None;
                    number += 1;
                }
                Output::Datagram { side, to, data } => {
                    if let Some((sockets, _)) = &sockets
                        && let Err(e) = sockets[side as usize].send_to(&data, to)
                    {
                        warn!("packet not sent: {e}");
                    }
                }
                Output::Event(event) => {
                    let over = matches!(event, Event::Ended(_));
                    on_event(&mut session, event);
                    if over {
                        return;
                    }
                }
            }
        }
        let now = Instant::now();
        let wait = session
            .timeout()
            .map_or(PAUSE, |t| t.saturating_duration_since(now));
        let (from, input) = match arrived.recv_timeout(wait) {
            Ok(input) => input,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let now = Instant::now();
        match input {
            Input::Do(task) => task(&mut session, now),
            Input::Datagram(side, from, data) => session.datagram(side, from, &data, now),
            _ if from != number => {}
            Input::Opened(opened) => {
                let local = opened
                    .each_ref()
                    .map(|s| s.local_addr().expect("an address"));
                if sockets
                    .as_ref()
                    .is_none_or(|(s, _)| !Arc::ptr_eq(&s[0], &opened[0]))
                {
                    let running = Arc::new(AtomicBool::new(true));
                    for (side, socket) in [Side::Send, Side::Receive].into_iter().zip(&opened) {
                        let (socket, inputs) = (socket.clone(), inputs.clone());
                        let running = running.clone();
                        let work = move || listen(side, &socket, &inputs, &running);
                        net.spawn(Kind::Udp, Box::new(work));
                    }
                    sockets = Some((opened, Running(running)));
                }
                session.opened(local, now);
            }
            Input::Message(message) => session.message(&message, now),
            Input::Closed { refused } => session.closed(refused, now),
        }
    }
}

fn listen(side: Side, socket: &UdpSocket, inputs: &Sender<Numbered>, running: &AtomicBool) {
    let _ = socket.set_read_timeout(Some(Duration::from_millis(500)));
    let mut packet = [0; 2000];
    while running.load(Ordering::Relaxed) {
        if let Ok((length, from)) = socket.recv_from(&mut packet) {
            let input = Input::Datagram(side, from, packet[..length].to_vec());
            if inputs.send((0, input)).is_err() {
                return;
            }
        }
    }
}

/// Open the websocket. `Err(true)` if the server refuses us.
fn open(net: &dyn Net, url: &str, token: &str) -> Result<WebSocket<Box<dyn Stream>>, bool> {
    let failed = |e: &dyn std::fmt::Display| {
        warn!("websocket: {e}");
        false
    };
    let mut request = url.into_client_request().map_err(|e| failed(&e))?;
    let uri = request.uri();
    let tls = match uri.scheme_str() {
        Some("wss") => true,
        Some("ws") => false,
        _ => return Err(failed(&"not the address of a websocket")),
    };
    // An IPv6 address is in brackets.
    let host = uri
        .host()
        .unwrap_or("")
        .trim_matches(['[', ']'])
        .to_string();
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let header = format!("Bearer {token}")
        .parse()
        .map_err(|_| failed(&"unusable token"))?;
    request.headers_mut().insert("authorization", header);

    let stream = net.connect(&host, port, tls, CONNECT);
    let mut stream = stream.map_err(|e| failed(&e))?;
    stream.set_patience(CONNECT).map_err(|e| failed(&e))?;
    // The buffer is filled with zeros before every look at the socket.
    let config = WebSocketConfig::default()
        .read_buffer_size(4096)
        .write_buffer_size(4096);
    match tungstenite::client::client_with_config(request, stream, Some(config)) {
        Ok((mut websocket, _)) => {
            let patience = websocket.get_mut().set_patience(PAUSE);
            patience.map_err(|e| failed(&e))?;
            Ok(websocket)
        }
        Err(HandshakeError::Failure(Error::Http(answer))) => {
            failed(&answer.status());
            Err(answer.status().is_client_error())
        }
        Err(e) => Err(failed(&e)),
    }
}

/// Reading waited for as long as it may. Nothing is wrong.
fn is_pause(e: &Error) -> bool {
    matches!(e, Error::Io(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut))
}

/// Returns when the websocket is closed. `Err(true)` if the server refuses us.
fn talk(
    net: &dyn Net,
    url: &str,
    token: &str,
    sockets: Option<[Arc<UdpSocket>; 2]>,
    number: u32,
    inputs: &Sender<Numbered>,
    messages: &Receiver<Vec<u8>>,
) -> Result<(), bool> {
    let failed = |e: &dyn std::fmt::Display| {
        warn!("websocket: {e}");
        false
    };
    let mut websocket = open(net, url, token)?;
    let own = websocket.get_ref().local_ip().map_err(|e| failed(&e))?;
    // Those of another network are of no use any more.
    let here = |s: &UdpSocket| s.local_addr().is_ok_and(|a| a.ip() == own);
    let sockets = match sockets.filter(|s| here(&s[0])) {
        Some(sockets) => sockets,
        None => {
            let open = || {
                UdpSocket::bind((own, 0))
                    .map(Arc::new)
                    .map_err(|e| failed(&e))
            };
            [open()?, open()?]
        }
    };
    let _ = inputs.send((number, Input::Opened(sockets)));

    loop {
        loop {
            match messages.try_recv() {
                Ok(message) => websocket
                    .send(Message::Binary(message.into()))
                    .map_err(|e| failed(&e))?,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    let _ = websocket.close(None);
                    let _ = websocket.flush();
                    return Ok(());
                }
            }
        }
        match websocket.read() {
            Ok(Message::Binary(message)) => {
                let _ = inputs.send((number, Input::Message(message.into())));
            }
            Ok(_) => {}
            Err(e) if is_pause(&e) => {}
            Err(Error::ConnectionClosed | Error::AlreadyClosed) => return Ok(()),
            Err(e) => return Err(failed(&e)),
        }
    }
}

/// Open a websocket and have the server send a text back, to test a [`Net`] with a
/// public server.
pub fn echo(net: &dyn Net, url: &str) -> Result<(), String> {
    const TEXT: &str = "Hello from p4m";
    let mut websocket = open(net, url, "none").map_err(|_| "not opened, see the log")?;
    let sent = websocket.send(Message::Text(TEXT.into()));
    sent.map_err(|e| e.to_string())?;
    let end = Instant::now() + CONNECT;
    while Instant::now() < end {
        match websocket.read() {
            Ok(Message::Text(answer)) if answer.as_str() == TEXT => {
                let _ = websocket.close(None);
                return Ok(());
            }
            Ok(_) => {}
            Err(e) if is_pause(&e) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("no echo".into())
}
