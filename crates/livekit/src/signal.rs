//! The conversation with the server over the websocket: joining, keeping the connection
//! and getting it back (`SignalClient.ts` in client-sdk-js).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use log::{info, warn};
use prost::Message;

use crate::proto::{
    Action, Join, Leave, Ping, Reason, Request, Response, SignalRequest, SignalResponse,
};

/// The version of the protocol that we speak. From 13 on the server says what to do
/// when it ends the connection.
const PROTOCOL: u32 = 15;

/// For opening the websocket, and again for the server's first message.
const PATIENCE: Duration = Duration::from_secs(10);
/// So often we try to continue. After that the server has forgotten us.
const RESUMES: u32 = 3;
/// Without a connection for this long the call is over.
const GIVE_UP: Duration = Duration::from_secs(60);
const MAX_PAUSE: Duration = Duration::from_secs(5);

/// Why there is no connection any more, and no new one will be tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// We left.
    Left,
    /// The server does not accept the token. A new one may help.
    Refused,
    /// The server cannot be reached.
    Unreachable,
    /// The server wants us gone.
    Dismissed(Reason),
}

/// What the caller has to do.
#[derive(PartialEq)]
pub enum Step {
    /// Open a websocket with the header `Authorization: Bearer <token>`, instead of the
    /// last one if there is still one.
    Connect {
        url: String,
        token: String,
        /// We may continue where we were.
        resume: bool,
    },
    /// Send this as one binary message.
    Send(Vec<u8>),
    Close,
    News(News),
}

#[derive(Debug, PartialEq)]
pub enum News {
    /// We are in the room, as somebody new. Nothing of before counts any more.
    Joined(Join),
    /// The connection is back, and for the server we were never gone.
    Resumed,
    /// The connection is lost. It is tried again.
    Lost,
    Message(Response),
    End(End),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Connect at this time.
    Pause(Instant),
    /// The caller opens the websocket.
    Opening(Instant),
    /// It is open, the server has not said anything.
    Greeting(Instant),
    Ready,
    Over,
}

pub struct Signal {
    server: String,
    /// The server sends new ones, because they expire. A secret.
    token: String,
    /// The server's name for our stay in the room.
    sid: Option<String>,
    state: State,
    /// Since when there is no connection, and how often it was tried.
    lost: Instant,
    tries: u32,
    start: Instant,
    ping_every: Duration,
    ping_timeout: Duration,
    ping_at: Instant,
    heard: Instant,
    rtt: Duration,
    /// Requests for when the connection is back.
    waiting: Vec<Vec<u8>>,
    steps: VecDeque<Step>,
}

impl Signal {
    /// `server` begins with `wss://` or `https://`, or without the `s`.
    pub fn new(server: &str, token: &str, now: Instant) -> Self {
        let server = match server.split_once("://") {
            Some(("https", rest)) => format!("wss://{rest}"),
            Some(("http", rest)) => format!("ws://{rest}"),
            _ => server.to_string(),
        };
        Self {
            server: server.trim_end_matches('/').to_string(),
            token: token.into(),
            sid: None,
            state: State::Pause(now),
            lost: now,
            tries: 0,
            start: now,
            ping_every: Duration::from_secs(5),
            ping_timeout: Duration::from_secs(15),
            ping_at: now,
            heard: now,
            rtt: Duration::ZERO,
            waiting: Vec::new(),
            steps: VecDeque::new(),
        }
    }

    fn url(&self) -> String {
        // The older path: it has one connection for sending and one for receiving.
        let mut url = format!(
            "{}/rtc?protocol={PROTOCOL}&sdk=rust&version={}&auto_subscribe=0",
            self.server,
            env!("CARGO_PKG_VERSION")
        );
        if let Some(sid) = &self.sid {
            url += &format!("&reconnect=1&sid={sid}");
        }
        url
    }

    pub fn is_ready(&self) -> bool {
        self.state == State::Ready
    }

    /// The websocket is open.
    pub fn opened(&mut self, now: Instant) {
        if let State::Opening(_) = self.state {
            self.state = State::Greeting(now + PATIENCE);
        }
    }

    /// The websocket is closed or could not be opened. `refused`: the server answered
    /// with a status of 4xx.
    pub fn closed(&mut self, refused: bool, now: Instant) {
        match self.state {
            State::Pause(_) | State::Over => {}
            _ if refused && self.sid.is_none() => self.end(End::Refused),
            _ => {
                if refused {
                    // It does not know us any more. The token may still be good.
                    self.sid = None;
                }
                self.try_again(now);
            }
        }
    }

    /// Get a new connection although this one seems to work. `resume`: continue where we
    /// are, otherwise begin anew.
    pub fn reconnect(&mut self, resume: bool, now: Instant) {
        if self.state == State::Over {
            return;
        }
        if !resume {
            self.sid = None;
        }
        self.steps.push_back(Step::Close);
        self.try_again(now);
    }

    fn try_again(&mut self, now: Instant) {
        if self.state == State::Ready {
            self.lost = now;
            self.tries = 0;
            self.steps.push_back(Step::News(News::Lost));
        }
        if now >= self.lost + GIVE_UP {
            self.end(End::Unreachable);
            return;
        }
        if self.tries >= RESUMES {
            self.sid = None;
        }
        let pause = Duration::from_millis(300) * self.tries * self.tries;
        self.tries += 1;
        self.state = State::Pause(now + pause.min(MAX_PAUSE));
    }

    fn end(&mut self, end: End) {
        self.state = State::Over;
        self.waiting.clear();
        self.steps.push_back(Step::Close);
        self.steps.push_back(Step::News(News::End(end)));
    }

    /// Say goodbye.
    pub fn leave(&mut self) {
        if self.state == State::Over {
            return;
        }
        if self.is_ready() {
            self.send(Request::Leave(Leave {
                reason: Reason::ClientInitiated.into(),
                action: Action::Disconnect.into(),
            }));
        }
        self.end(End::Left);
    }

    /// Without a connection the request waits. It is dropped if we have to join anew.
    pub fn send(&mut self, request: Request) {
        let message = encode(request);
        match self.state {
            State::Ready => self.steps.push_back(Step::Send(message)),
            State::Over => {}
            _ => self.waiting.push(message),
        }
    }

    /// Like `send`, but before everything that waited. For what comes first after
    /// [`News::Resumed`].
    pub fn send_first(&mut self, request: Request) {
        let first = self.steps.iter().position(|s| matches!(s, Step::Send(_)));
        let at = first.unwrap_or(self.steps.len());
        self.steps.insert(at, Step::Send(encode(request)));
    }

    /// A binary message has arrived.
    pub fn message(&mut self, message: &[u8], now: Instant) {
        let message = match SignalResponse::decode(message) {
            Ok(message) => message.message,
            Err(e) => {
                warn!("unreadable message from LiveKit: {e}");
                return;
            }
        };
        self.heard = now;
        // One that we do not know.
        let Some(message) = message else {
            return;
        };
        match (self.state, message) {
            (State::Greeting(_) | State::Ready, Response::Leave(leave)) => {
                self.dismissed(&leave, now);
            }
            (State::Greeting(_), Response::Join(join)) => {
                self.sid = join.participant.as_ref().map(|p| p.sid.clone());
                let secs = |n: i32, or: Duration| match u64::try_from(n) {
                    Ok(n) if n > 0 => Duration::from_secs(n),
                    _ => or,
                };
                self.ping_every = secs(join.ping_interval, self.ping_every);
                self.ping_timeout = secs(join.ping_timeout, self.ping_timeout);
                self.waiting.clear();
                self.ready(News::Joined(join), now);
            }
            (State::Greeting(_), Response::Reconnect(_)) if self.sid.is_some() => {
                self.ready(News::Resumed, now);
            }
            (State::Ready, Response::RefreshToken(token)) => self.token = token,
            (State::Ready, Response::Pong(pong)) => {
                let up = now.duration_since(self.start);
                let sent = Duration::from_millis(pong.ping.try_into().unwrap_or(0));
                self.rtt = up.saturating_sub(sent);
            }
            (State::Ready, message) => self.steps.push_back(Step::News(News::Message(message))),
            // It was still on its way to the last connection.
            _ => {}
        }
    }

    fn ready(&mut self, news: News, now: Instant) {
        self.state = State::Ready;
        self.ping_at = now + self.ping_every;
        self.steps.push_back(Step::News(news));
        let waiting = std::mem::take(&mut self.waiting);
        self.steps.extend(waiting.into_iter().map(Step::Send));
    }

    fn dismissed(&mut self, leave: &Leave, now: Instant) {
        let (reason, action) = (leave.reason(), leave.action());
        info!("LiveKit ends the connection: {reason:?}, {action:?}");
        match action {
            Action::Disconnect => self.end(End::Dismissed(reason)),
            Action::Resume => self.reconnect(true, now),
            Action::Reconnect => self.reconnect(false, now),
        }
    }

    /// Call it after everything else, again and again until there is nothing left to do.
    pub fn step(&mut self, now: Instant) -> Option<Step> {
        if self.steps.is_empty() {
            self.on_time(now);
        }
        self.steps.pop_front()
    }

    fn on_time(&mut self, now: Instant) {
        match self.state {
            State::Pause(until) if now >= until => {
                self.state = State::Opening(now + PATIENCE);
                self.steps.push_back(Step::Connect {
                    url: self.url(),
                    token: self.token.clone(),
                    resume: self.sid.is_some(),
                });
            }
            State::Opening(until) | State::Greeting(until) if now >= until => {
                warn!("LiveKit does not answer");
                self.reconnect(true, now);
            }
            State::Ready if now >= self.heard + self.ping_timeout => {
                warn!("nothing from LiveKit for {:?}", self.ping_timeout);
                self.reconnect(true, now);
            }
            State::Ready if now >= self.ping_at => {
                self.ping_at = now + self.ping_every;
                self.send(Request::Ping(Ping {
                    timestamp: now.duration_since(self.start).as_millis() as i64,
                    rtt: self.rtt.as_millis() as i64,
                }));
            }
            _ => {}
        }
    }

    /// When to call [`Signal::step`] even if nothing happens.
    pub fn timeout(&self) -> Option<Instant> {
        match self.state {
            State::Pause(at) | State::Opening(at) | State::Greeting(at) => Some(at),
            State::Ready => Some(self.ping_at.min(self.heard + self.ping_timeout)),
            State::Over => None,
        }
    }
}

fn encode(request: Request) -> Vec<u8> {
    let message = Some(request);
    SignalRequest { message }.encode_to_vec()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::proto::{Mute, Participant, Pong, Reconnect};

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    pub(crate) fn message(message: Response) -> Vec<u8> {
        let message = Some(message);
        SignalResponse { message }.encode_to_vec()
    }

    pub(crate) fn join() -> Response {
        Response::Join(Join {
            participant: Some(Participant {
                sid: "PA_1".into(),
                ..Default::default()
            }),
            ping_interval: 5,
            ping_timeout: 15,
            ..Default::default()
        })
    }

    fn steps(signal: &mut Signal, now: Instant) -> Vec<Step> {
        std::iter::from_fn(|| signal.step(now)).collect()
    }

    fn url(steps: &[Step]) -> &str {
        match steps.last() {
            Some(Step::Connect { url, .. }) => url,
            _ => panic!("no new connection"),
        }
    }

    fn request(step: &Step) -> Request {
        match step {
            Step::Send(bytes) => SignalRequest::decode(&bytes[..]).unwrap().message.unwrap(),
            _ => panic!("no request"),
        }
    }

    fn mute(sid: &str) -> Request {
        Request::Mute(Mute {
            sid: sid.into(),
            muted: true,
        })
    }

    /// In the room since `now`.
    fn joined(now: Instant) -> Signal {
        let mut signal = Signal::new("https://sfu.b.org/", "secret", now);
        steps(&mut signal, now);
        signal.opened(now);
        signal.message(&message(join()), now);
        let steps = steps(&mut signal, now);
        assert!(matches!(steps[..], [Step::News(News::Joined(_))]));
        signal
    }

    #[test]
    fn the_token_is_not_in_the_address() {
        let now = Instant::now();
        let mut signal = Signal::new("https://sfu.b.org/", "secret", now);
        let steps = steps(&mut signal, now);
        let [Step::Connect { url, token, .. }] = &steps[..] else {
            panic!();
        };
        assert!(url.starts_with("wss://sfu.b.org/rtc?protocol="));
        assert!(!url.contains("secret") && !url.contains("reconnect"));
        assert_eq!(token, "secret");
    }

    #[test]
    fn pings_and_notices_silence() {
        let now = Instant::now();
        let mut signal = joined(now);
        assert_eq!(signal.timeout(), Some(now + secs(5)));
        assert!(steps(&mut signal, now + secs(4)).is_empty());
        let ping = steps(&mut signal, now + secs(5));
        let Request::Ping(ping) = request(&ping[0]) else {
            panic!();
        };
        assert_eq!(ping.timestamp, 5000);
        let pong = Response::Pong(Pong { ping: 5000 });
        signal.message(&message(pong), now + Duration::from_millis(5040));
        assert_eq!(signal.rtt, Duration::from_millis(40));
        steps(&mut signal, now + secs(10));
        steps(&mut signal, now + secs(15));
        let steps = steps(&mut signal, now + secs(21));
        assert!(steps[..2] == [Step::Close, Step::News(News::Lost)]);
        assert!(url(&steps).ends_with("&reconnect=1&sid=PA_1"));
    }

    #[test]
    fn requests_wait_for_the_connection() {
        let now = Instant::now();
        let mut signal = joined(now);
        signal.message(&message(Response::RefreshToken("newer".into())), now);
        signal.closed(false, now);
        signal.send(mute("a"));
        let lost = steps(&mut signal, now);
        assert!(matches!(&lost[1], Step::Connect { token, .. } if token == "newer"));
        signal.opened(now);
        // The last connection is still heard.
        signal.message(&message(Response::RefreshToken("x".into())), now);
        signal.message(&message(Response::Reconnect(Reconnect {})), now);
        assert!(signal.step(now) == Some(Step::News(News::Resumed)));
        signal.send_first(mute("first"));
        let sent = steps(&mut signal, now);
        assert_eq!(request(&sent[0]), mute("first"));
        assert_eq!(request(&sent[1]), mute("a"));
    }

    #[test]
    fn joins_anew_when_it_cannot_continue() {
        let now = Instant::now();
        let mut signal = joined(now);
        signal.closed(false, now);
        signal.send(mute("a"));
        for _ in 0..RESUMES {
            assert!(url(&steps(&mut signal, now + secs(20))).contains("reconnect"));
            signal.closed(false, now + secs(1));
        }
        assert!(!url(&steps(&mut signal, now + secs(20))).contains("reconnect"));
        signal.opened(now + secs(20));
        signal.message(&message(join()), now + secs(20));
        // The old request is for a track that is gone.
        let steps = steps(&mut signal, now + secs(20));
        assert!(matches!(steps[..], [Step::News(News::Joined(_))]));
    }

    #[test]
    fn a_refusal_ends_it() {
        let now = Instant::now();
        let mut signal = Signal::new("wss://sfu.b.org", "old", now);
        steps(&mut signal, now);
        signal.closed(true, now);
        let end = steps(&mut signal, now);
        assert!(end[1] == Step::News(News::End(End::Refused)));
        assert_eq!(signal.timeout(), None);
        // But not if only the last stay is forgotten.
        let mut signal = joined(now);
        signal.closed(false, now);
        steps(&mut signal, now);
        signal.closed(true, now);
        assert!(!url(&steps(&mut signal, now + secs(1))).contains("reconnect"));
    }

    #[test]
    fn gives_up_after_a_minute() {
        let start = Instant::now();
        let mut signal = joined(start);
        signal.closed(false, start);
        let (end, now) = loop {
            let now = signal.timeout().unwrap();
            if let Some(Step::News(News::End(end))) = steps(&mut signal, now).pop() {
                break (end, now);
            }
            signal.closed(false, now);
            if signal.timeout().is_none() {
                let Some(Step::News(News::End(end))) = steps(&mut signal, now).pop() else {
                    panic!();
                };
                break (end, now);
            }
        };
        assert_eq!(end, End::Unreachable);
        assert!((60..70).contains(&now.duration_since(start).as_secs()));
    }

    #[test]
    fn the_server_says_how_to_go_on() {
        let now = Instant::now();
        let leave = |action: Action| {
            let mut signal = joined(now);
            let leave = Leave {
                reason: Reason::DuplicateIdentity.into(),
                action: action.into(),
            };
            signal.message(&message(Response::Leave(leave)), now);
            steps(&mut signal, now)
        };
        let gone = End::Dismissed(Reason::DuplicateIdentity);
        let end = leave(Action::Disconnect);
        assert!(end == [Step::Close, Step::News(News::End(gone))]);
        assert!(url(&leave(Action::Resume)).contains("reconnect"));
        assert!(!url(&leave(Action::Reconnect)).contains("reconnect"));
    }

    #[test]
    fn says_goodbye() {
        let now = Instant::now();
        let mut signal = joined(now);
        signal.leave();
        let steps = steps(&mut signal, now);
        assert!(matches!(request(&steps[0]), Request::Leave(_)));
        assert!(steps[1..] == [Step::Close, Step::News(News::End(End::Left))]);
        // Closing the websocket is no reason to come back.
        signal.closed(false, now);
        assert!(signal.step(now + secs(9)).is_none());
    }

    #[test]
    fn garbage_is_ignored() {
        let now = Instant::now();
        let mut signal = joined(now);
        signal.message(&[0xff; 9], now);
        // A message that did not exist when this was written: number 99.
        signal.message(&[0x9a, 0x06, 0x00], now);
        assert!(signal.step(now).is_none());
    }
}
