//! Websocket and UDP on the PC, for the shell and the tests. One thread has the session,
//! and one for each socket waits for what arrives.

use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use log::warn;
use tungstenite::client::IntoClientRequest;
use tungstenite::{Error, HandshakeError, Message};

use crate::session::{Event, Output, Session, Side};

/// How long a thread waits before it looks whether it is still needed. Also the longest
/// time a message for the websocket has to wait.
const PAUSE: Duration = Duration::from_millis(20);
const CONNECT: Duration = Duration::from_secs(5);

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
        session: Session,
        on_event: impl FnMut(&mut Session, Event) + Send + 'static,
    ) -> Self {
        let (inputs, arrived) = channel();
        let sender = inputs.clone();
        std::thread::spawn(move || run(session, on_event, &sender, &arrived));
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
                    std::thread::spawn(move || {
                        let closed = talk(&url, &token, old, number, &inputs, &messages);
                        let refused = closed == Err(true);
                        let _ = inputs.send((number, Input::Closed { refused }));
                    });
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
                        std::thread::spawn(move || listen(side, &socket, &inputs, &running));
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

/// Returns when the websocket is closed. `Err(true)` if the server refuses us.
fn talk(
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
    let mut request = url.into_client_request().map_err(|e| failed(&e))?;
    let uri = request.uri();
    // Certificates would need another crate, and the test server has none.
    if uri.scheme_str() != Some("ws") {
        return Err(failed(&"only ws:// on the PC"));
    }
    let server = (uri.host().unwrap_or(""), uri.port_u16().unwrap_or(80));
    let server = server.to_socket_addrs().map_err(|e| failed(&e))?.next();
    let server = server.ok_or_else(|| failed(&"no address"))?;
    let header = format!("Bearer {token}")
        .parse()
        .map_err(|_| failed(&"unusable token"))?;
    request.headers_mut().insert("authorization", header);

    let stream = TcpStream::connect_timeout(&server, CONNECT).map_err(|e| failed(&e))?;
    let _ = stream.set_nodelay(true);
    let own = stream.local_addr().map_err(|e| failed(&e))?.ip();
    let _ = stream.set_read_timeout(Some(CONNECT));
    let mut websocket = match tungstenite::client(request, stream) {
        Ok((websocket, _)) => websocket,
        Err(HandshakeError::Failure(Error::Http(answer))) => {
            failed(&answer.status());
            return Err(answer.status().is_client_error());
        }
        Err(e) => return Err(failed(&e)),
    };
    let _ = websocket.get_mut().set_read_timeout(Some(PAUSE));
    let sockets = match sockets {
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
            Err(Error::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(Error::ConnectionClosed | Error::AlreadyClosed) => return Ok(()),
            Err(e) => return Err(failed(&e)),
        }
    }
}
