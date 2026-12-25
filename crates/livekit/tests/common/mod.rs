//! A room on the test server without Matrix.

use std::path::Path;
use std::time::SystemTime;

use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

pub fn env(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testserver/data/env");
    let env = std::fs::read_to_string(path).expect("start testserver/up.sh first");
    let mut lines = env.lines().filter_map(|l| l.split_once('='));
    lines.find(|(n, _)| *n == name).unwrap().1.to_string()
}

pub fn token(identity: &str, video: Value) -> String {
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

/// A new room. The server does not make them by itself.
pub fn room(name: &str) -> String {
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

/// Something that looks like H.264 for everybody but a decoder.
pub fn picture(number: u32) -> Vec<u8> {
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
