//! Two of our clients in a room of the test server, without Matrix.
//!
//!   ../testserver/up.sh
//!   cargo test -p p4m-livekit --features pc --test livekit -- --ignored

use std::path::Path;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use p4m_livekit::crypt::Codec;
use p4m_livekit::pc::Call;
use p4m_livekit::session::{Event, Kind, Session, Side, Track};
use p4m_livekit::signal::End;
use ropus::{Application, Channels, DecodeMode, Decoder, Encoder};
use serde_json::{Value, json};
use sha2::Sha256;

fn env(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testserver/data/env");
    let env = std::fs::read_to_string(path).expect("start testserver/up.sh first");
    let mut lines = env.lines().filter_map(|l| l.split_once('='));
    lines.find(|(n, _)| *n == name).unwrap().1.to_string()
}

fn token(identity: &str, video: Value) -> String {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let now = now.unwrap().as_secs();
    let part = |value: Value| BASE64_URL_SAFE_NO_PAD.encode(value.to_string());
    let text = format!(
        "{}.{}",
        part(json!({"alg": "HS256", "typ": "JWT"})),
        part(
            json!({"iss": "p4m", "sub": identity, "nbf": now - 10, "exp": now + 3600, "video": video})
        ),
    );
    let mut mac = Hmac::<Sha256>::new_from_slice(env("LIVEKIT_SECRET").as_bytes()).unwrap();
    mac.update(text.as_bytes());
    let signature = BASE64_URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{text}.{signature}")
}

/// Sends a tone until the call ends.
fn play(call: &Call, pitch: f32) {
    let call = call.clone();
    std::thread::spawn(move || {
        let builder = Encoder::builder(48_000, Channels::Mono, Application::Voip);
        let mut encoder = builder.build().unwrap();
        let start = Instant::now();
        let mut packet = [0; 1000];
        for i in 0..60 * 50 {
            let sample = |n: usize| {
                let time = (i * 960 + n) as f32 / 48_000.0;
                (time * pitch * std::f32::consts::TAU).sin() * 0.3
            };
            let pcm: Vec<f32> = (0..960).map(sample).collect();
            let length = encoder.encode_float(&pcm, &mut packet).unwrap();
            let packet = packet[..length].to_vec();
            let time = Duration::from_millis(20) * i as u32;
            std::thread::sleep((start + time).saturating_duration_since(Instant::now()));
            call.with(move |s, now| s.send_sound(&packet, time, -10, now));
        }
    });
}

/// Something that looks like H.264 for everybody but a decoder.
fn picture(number: u32) -> Vec<u8> {
    let key = number.is_multiple_of(10);
    let mut frame = Vec::new();
    if key {
        frame.extend([0, 0, 0, 1, 0x67, 0x42, 0, 0x0a, 0xf8, 0x41, 0xa2]);
        frame.extend([0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80]);
    }
    frame.extend([0, 0, 0, 1, if key { 0x65 } else { 0x41 }, 0x88, 0x84]);
    // Several packets.
    frame.extend((0..4000).map(|i: u32| (i * number) as u8 | 0x10));
    frame
}

/// The pitch of a tone, by counting how often it goes up through zero.
fn pitch(pcm: &[f32]) -> f32 {
    let ups = pcm.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0);
    ups.count() as f32 * 48_000.0 / pcm.len() as f32
}

/// A new room. The server does not make them by itself.
fn room(name: &str) -> String {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let room = format!("{name}{}", now.unwrap().as_nanos());
    admin(
        "CreateRoom",
        json!({"name": room}),
        json!({"roomCreate": true}),
    );
    room
}

fn admin(what: &str, request: Value, may: Value) {
    let url = format!(
        "http://{}:17880/twirp/livekit.RoomService/{what}",
        env("HOST_IP")
    );
    ureq::post(url)
        .header("authorization", format!("Bearer {}", token("", may)))
        .content_type("application/json")
        .send(request.to_string())
        .unwrap();
}

struct Client {
    call: Call,
    events: Receiver<Event>,
}

impl Client {
    fn join(room: &str, name: &str, prepare: impl FnOnce(&mut Session)) -> Self {
        Self::join_with(room, name, false, prepare)
    }

    fn join_with(
        room: &str,
        name: &str,
        encrypted: bool,
        prepare: impl FnOnce(&mut Session),
    ) -> Self {
        let token = token(
            name,
            json!({"room": room, "roomJoin": true, "canPublish": true, "canSubscribe": true}),
        );
        let server = format!("ws://{}:17880", env("HOST_IP"));
        let mut session = Session::new(&server, &token, encrypted, Instant::now());
        prepare(&mut session);
        let (sender, events) = channel();
        let call = Call::start(session, move |_, event| {
            let _ = sender.send(event);
        });
        Self { call, events }
    }

    /// Wait for an event for which `pick` returns something.
    fn until<T>(&self, what: &str, mut pick: impl FnMut(Event) -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(20);
        while let Ok(event) = self.events.recv_timeout(end - Instant::now()) {
            if let Some(found) = pick(event) {
                return found;
            }
        }
        panic!("no {what}");
    }

    fn until_up(&self, side: Side) {
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            let (sender, up) = channel();
            self.call.with(move |s, _| {
                let _ = sender.send(s.is_up(side));
            });
            if up.recv().expect("the call is over") {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("{side:?} does not get through");
    }

    fn until_event(&self, event: &Event) {
        self.until(&format!("{event:?}"), |e| (e == *event).then_some(()));
    }

    /// Half a second of sound of this track, from now on.
    fn listen(&self, id: &str) -> Vec<f32> {
        while self.events.try_recv().is_ok() {}
        let mut decoder = Decoder::new(48_000, Channels::Mono).unwrap();
        let mut pcm = Vec::new();
        while pcm.len() < 24_000 {
            let frame = self.until("sound", |e| match e {
                Event::Frame(frame) if frame.id == id => Some(frame),
                _ => None,
            });
            assert_eq!(frame.codec, Codec::Opus);
            let mut part = [0.0; 5760];
            let length = decoder.decode_float(&frame.data, &mut part, DecodeMode::Normal);
            pcm.extend(&part[..length.unwrap()]);
        }
        // Until the decoder has settled.
        pcm.split_off(4800)
    }

    fn track(&self, kind: Kind) -> Track {
        self.until("track", |e| match e {
            Event::Track(track) if track.kind == kind => Some(track),
            _ => None,
        })
    }
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn a_wrong_token_is_refused() {
    let server = format!("ws://{}:17880", env("HOST_IP"));
    let session = Session::new(&server, "x.y.z", false, Instant::now());
    let (sender, events) = channel();
    let _call = Call::start(session, move |_, event| sender.send(event).unwrap());
    let event = events.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(event, Event::Ended(End::Refused));
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn tracks_come_and_go() {
    let room = room("tracks");
    let anna = Client::join(&room, "anna", |_| {});
    anna.until_event(&Event::Connected);
    let ben = Client::join(&room, "ben", |s| s.publish(Kind::Audio, (0, 0)));
    ben.until_event(&Event::Connected);
    let track = anna.track(Kind::Audio);
    assert_eq!((&*track.identity, track.muted), ("ben", false));

    ben.call.with(|s, _| s.mute(Kind::Audio, true));
    let muted = anna.track(Kind::Audio);
    assert_eq!((&muted.id, muted.muted), (&track.id, true));

    ben.call.with(|s, _| s.publish(Kind::Video, (320, 240)));
    assert_eq!(anna.track(Kind::Video).size, (320, 240));

    ben.call.with(|s, _| s.leave());
    ben.until_event(&Event::Ended(End::Left));
    anna.until_event(&Event::Gone { id: track.id });
    anna.call.with(|s, _| s.leave());
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn both_connections_work_and_come_back() {
    let room = room("connections");
    let ben = Client::join(&room, "ben", |s| {
        s.publish(Kind::Audio, (0, 0));
        s.publish(Kind::Video, (320, 240));
    });
    let anna = Client::join(&room, "anna", |_| {});
    let track = anna.track(Kind::Audio);
    ben.until_up(Side::Send);
    anna.until_up(Side::Receive);

    for client in [&anna, &ben] {
        client.call.with(|s, now| s.reconnect(true, now));
        client.until_event(&Event::Interrupted);
        client.until_event(&Event::Connected);
    }
    // A new way for the packets was looked for, so this says something.
    std::thread::sleep(Duration::from_millis(500));
    ben.until_up(Side::Send);
    anna.until_up(Side::Receive);

    // From the beginning. The others see somebody new.
    ben.call.with(|s, now| s.reconnect(false, now));
    anna.until_event(&Event::Gone { id: track.id });
    anna.track(Kind::Audio);
    ben.until_event(&Event::Connected);
    ben.until_up(Side::Send);
    for client in [anna, ben] {
        client.call.with(|s, _| s.leave());
        client.until_event(&Event::Ended(End::Left));
    }
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn a_tone_gets_through_encrypted() {
    let room = room("tone");
    let ben = Client::join_with(&room, "ben", true, |s| {
        s.publish(Kind::Audio, (0, 0));
        s.set_own_key(0, &[1; 32]);
    });
    play(&ben.call, 440.0);
    let anna = Client::join_with(&room, "anna", true, |s| s.set_key("ben", 0, &[1; 32]));
    let track = anna.track(Kind::Audio);
    let found = pitch(&anna.listen(&track.id));
    assert!((430.0..450.0).contains(&found), "{found}");

    // Nothing to hear without the new key, and then again.
    ben.call.with(|s, _| s.set_own_key(1, &[2; 32]));
    std::thread::sleep(Duration::from_millis(500));
    while anna.events.try_recv().is_ok() {}
    std::thread::sleep(Duration::from_millis(500));
    assert!(anna.events.try_recv().is_err());
    anna.call.with(|s, _| s.set_key("ben", 1, &[2; 32]));
    let found = pitch(&anna.listen(&track.id));
    assert!((430.0..450.0).contains(&found), "{found}");

    // It goes on after a lost websocket and after joining anew.
    ben.call.with(|s, now| s.reconnect(true, now));
    anna.listen(&track.id);
    ben.call.with(|s, now| s.reconnect(false, now));
    let track = anna.track(Kind::Audio);
    let found = pitch(&anna.listen(&track.id));
    assert!((430.0..450.0).contains(&found), "{found}");
    for client in [&anna, &ben] {
        client.call.with(|s, _| s.leave());
    }
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn a_video_gets_through() {
    for encrypted in [true, false] {
        let room = room("video");
        let ben = Client::join_with(&room, "ben", encrypted, |s| {
            s.publish(Kind::Video, (128, 96));
            s.set_own_key(0, &[1; 32]);
        });
        let call = ben.call.clone();
        std::thread::spawn(move || {
            for i in 1..300 {
                let time = Duration::from_millis(50) * i;
                call.with(move |s, now| s.send_picture(&picture(i), time, now));
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let anna = Client::join_with(&room, "anna", encrypted, |_| {});
        let track = anna.track(Kind::Video);
        std::thread::sleep(Duration::from_millis(500));
        // Nobody has asked for it.
        assert!(anna.events.try_recv().is_err());
        let id = track.id.clone();
        anna.call.with(move |s, _| s.watch(&id, true));
        if encrypted {
            std::thread::sleep(Duration::from_millis(500));
            anna.call.with(|s, _| s.set_key("ben", 0, &[1; 32]));
            ben.until("wish for a picture", |e| {
                (e == Event::KeyFrameWanted).then_some(())
            });
        }
        for i in 0..30 {
            let frame = anna.until("picture", |e| match e {
                Event::Frame(frame) => Some(frame),
                _ => None,
            });
            assert_eq!((&frame.id, frame.codec), (&track.id, Codec::H264));
            assert!(i > 0 || encrypted || frame.key);
            let same = |n: &u32| {
                let sent = picture(*n);
                // The settings are changed a little on the way.
                frame.data[frame.data.len() - 4003..] == sent[sent.len() - 4003..]
            };
            let number = (1..300).find(same).expect("another picture");
            assert_eq!(frame.key, number.is_multiple_of(10));
            assert!(i == 0 || !frame.gap);
        }
        for client in [&anna, &ben] {
            client.call.with(|s, _| s.leave());
        }
    }
}
