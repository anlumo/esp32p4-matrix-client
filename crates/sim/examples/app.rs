//! The whole app on the PC, operated by commands on stdin, for tests with Element Web
//! (testserver/test_pictures.py and test_changes.py):
//!
//!   cargo run -p p4m-sim --example app -- <server> <user> <password>
//!
//! tap <x> <y>, hold <x> <y>, drag <x> <y> <x> <y>, type <text>, accept, shoot <name>,
//! join <room>, open <room>, rows, viewer, slowest, quit. Each one ends with a line "ok".

#[path = "../tests/common/mod.rs"]
mod common;

use p4m_core::channel::{channel, TryRecvError};
use std::io::BufRead;
use std::time::{Duration, Instant};

use p4m_sim::Sim;
use p4m_ui::slint::{ComponentHandle, Image, Model};
use p4m_ui::{Chat, Viewer};
use ruma::RoomId;

fn main() {
    p4m_sim::host::start_log();
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [server, user, password] = &arguments[..] else {
        panic!("app <server> <user> <password>");
    };
    let (mut device, matrix, _) = common::device(|| {});
    matrix.login(server.clone(), user.clone(), password.clone());

    let (tx, commands) = channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            if tx.send(line.unwrap()).is_err() {
                return;
            }
        }
    });
    let mut slowest = Duration::ZERO;
    loop {
        // One picture of the main loop, as on the board.
        let update = device.updates.recv_timeout(Duration::from_millis(5));
        let start = Instant::now();
        if let Ok(update) = update {
            device.ui.update(update);
        }
        device.sim.update();
        slowest = slowest.max(start.elapsed());

        let line = match commands.try_recv() {
            Ok(line) => line,
            Err(TryRecvError::Empty) => continue,
            Err(TryRecvError::Disconnected) => return,
        };
        let (command, rest) = line.split_once(' ').unwrap_or((&line, ""));
        let at: Vec<f32> = rest.split(' ').filter_map(|n| n.parse().ok()).collect();
        match (command, &at[..]) {
            ("tap", [x, y]) => device.sim.tap(*x, *y),
            ("hold", [x, y]) => {
                device.sim.press(*x, *y);
                device.run(Duration::from_millis(700));
                device.sim.release(*x, *y);
            }
            ("type", _) => device.sim.type_text(rest),
            ("accept", _) => device.sim.accept(),
            ("drag", [x, y, to_x, to_y]) => device.sim.drag((*x, *y), (*to_x, *to_y)),
            ("shoot", _) => device.sim.shoot(rest),
            ("join", _) => matrix.join(&RoomId::parse(rest).unwrap()),
            ("open", _) => {
                let chat = device.sim.app.global::<Chat>();
                chat.invoke_open(rest.into());
            }
            ("rows", _) => rows(&device.sim),
            ("viewer", _) => {
                let viewer = device.sim.app.global::<Viewer>();
                let (state, hint) = (viewer.get_state(), viewer.get_hint());
                let colors = corners(&viewer.get_pixels());
                println!("viewer|{}|{state:?}|{colors}|{hint}", viewer.get_shown());
            }
            ("slowest", _) => {
                println!("slowest|{}", slowest.as_millis());
                slowest = Duration::ZERO;
            }
            ("quit", _) => return,
            _ => println!("unknown command"),
        }
        println!("ok");
    }
}

fn rows(sim: &Sim) {
    let chat = sim.app.global::<Chat>();
    println!("room|{}|{}", chat.get_room(), chat.get_invited());
    for row in chat.get_messages().iter() {
        let picture = &row.picture;
        println!(
            "row|{}|{}|{:?}|{}x{}|{}|{}|{}",
            row.text.replace('\n', "\\n"),
            !picture.key.is_empty(),
            picture.state,
            picture.width,
            picture.height,
            corners(&picture.pixels),
            picture.hint,
            row.note
        );
    }
}

/// Size, and the colours in the middle of the four quarters: r, g, b, w for the pure
/// ones, k for black and x for others.
fn corners(image: &Image) -> String {
    let Some(pixels) = image.to_rgb8() else {
        return "none".into();
    };
    let (width, height) = (pixels.width() as usize, pixels.height() as usize);
    if width * height == 0 {
        return "none".into();
    }
    let name = |x: usize, y: usize| {
        let p = pixels.as_slice()[height * y / 4 * width + width * x / 4];
        match [p.r, p.g, p.b].map(|c| (c > 180, c < 75)) {
            [(true, _), (_, true), (_, true)] => 'r',
            [(_, true), (true, _), (_, true)] => 'g',
            [(_, true), (_, true), (true, _)] => 'b',
            [(true, _), (true, _), (true, _)] => 'w',
            [(_, true), (_, true), (_, true)] => 'k',
            _ => 'x',
        }
    };
    let letters: String = [(1, 1), (3, 1), (1, 3), (3, 3)]
        .map(|(x, y)| name(x, y))
        .iter()
        .collect();
    format!("{width}x{height} {letters}")
}
