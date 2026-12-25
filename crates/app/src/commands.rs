//! Calls by commands instead of touches, for the tests with Element Web
//! (testserver/test_app.py). The board and the PC understand the same ones:
//!
//! - `start ROOM`, `accept`, `decline`, `hangup`, `mute 1`, `mute 0`
//! - `video ROOM`, `accept video`: the same with the camera; `camera 1`, `camera 0`
//! - `join ROOM`: accept an invitation
//! - `state`: who we are, the phase of the call, for how many seconds we talk, the others
//! - `videos`: the camera, and whose picture or name is shown
//! - `sound`: how the packets of the others arrive, one line for each

use ruma::RoomId;

use crate::matrix::Matrix;

pub fn command(matrix: &Matrix, line: &str) -> String {
    let (what, rest) = line.split_once(' ').unwrap_or((line, ""));
    match (what, RoomId::parse(rest)) {
        ("start", Ok(room)) => matrix.call(&room, false),
        ("video", Ok(room)) => matrix.call(&room, true),
        ("join", Ok(room)) => matrix.join(&room),
        ("accept", _) => matrix.accept_call(rest == "video"),
        ("camera", _) => matrix.camera(rest == "1"),
        ("videos", _) => {
            let view = matrix.calls().view();
            return view.map_or("None\n".into(), |v| {
                format!("{:?} {:?}\n", v.camera, v.shown)
            });
        }
        ("decline", _) => matrix.decline_call(),
        ("hangup", _) => matrix.hang_up(),
        ("mute", _) => matrix.mute(rest == "1"),
        ("state", _) => return state(matrix),
        ("sound", _) => {
            let stats = matrix.calls().sound();
            return stats.iter().map(|s| format!("{s:?}\n")).collect();
        }
        _ => return format!("error: unknown command {line:?}\n"),
    }
    "ok\n".into()
}

fn state(matrix: &Matrix) -> String {
    let user = matrix.client().map(|c| c.user().to_string());
    let user = user.unwrap_or("nobody".into());
    match matrix.calls().view() {
        Some(view) => format!(
            "{user} {:?} {} {}\n",
            view.phase,
            view.since.map_or(0, |since| since.elapsed().as_secs()),
            view.others.join(", ")
        ),
        None => format!("{user} None 0\n"),
    }
}
