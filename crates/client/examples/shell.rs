//! A client on the command line, to test against other clients. Reads commands
//! from standard input and prints what changes.
//!
//!   cargo run -p p4m-client --features pc --example shell -- <user> <password> [flash]
//!
//! With a file for the flash the login in it goes on, also after `kill -9`.
//!
//! verify, accept, same, different, recover <key>, rooms, join <n>, send <n> <text>,
//! retry <n>, show <n>, chat <user>, trust, logout. Instead of <n> the room ID works too.
//! They run one after the other, but the text of a `send` is stored at once, as in the
//! app. Then the shell prints "accepted <text>".
//!
//! Calls: call <n> [ring|message], media <folder>, who <n>, token, decline, hangup.
//! Media keys are printed as a hash. `media` sends a tone and the video `send.h264` of
//! that folder, and writes the videos of the others into it.

mod calls;

use std::io::BufRead;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use p4m_client::api::Result;
use p4m_client::client::{Client, RoomInfo};
use p4m_client::pc::{FileFlash, http};
use p4m_client::room::SendState;
use p4m_client::trust::Verification;
use p4m_core::kv::{Flash, Kv, MemoryFlash};
use p4m_core::sas::PICTURES;

/// Prints what the media has to say. The rest would look like answers of the shell.
struct Log;

impl log::Log for Log {
    fn enabled(&self, about: &log::Metadata) -> bool {
        about.target().starts_with("p4m_livekit")
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            println!("{}: {}", record.target(), record.args());
        }
    }

    fn flush(&self) {}
}

fn main() {
    log::set_logger(&Log).unwrap();
    log::set_max_level(log::LevelFilter::Info);
    let mut args = std::env::args().skip(1);
    let (user, password) = (args.next().unwrap(), args.next().unwrap());
    let flash: Box<dyn Flash> = match args.next() {
        Some(file) => Box::new(FileFlash::open(Path::new(&file), 8 << 20).unwrap()),
        None => Box::new(MemoryFlash::new(8 << 20)),
    };
    let kv = Arc::new(Kv::open(flash).unwrap());
    let env = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testserver/data/env");
    let env = std::fs::read_to_string(env).unwrap();
    let host = env.lines().find_map(|l| l.strip_prefix("HOST_IP="));
    let client = Client::restore(http(), kv.clone()).unwrap();
    let client = client.unwrap_or_else(|| {
        let server = format!("http://{}:18008", host.unwrap());
        Client::login(http(), kv, &server, &user, &password, "p4m shell").unwrap()
    });
    let client = Arc::new(client);
    println!("logged in as {}, {}", client.user(), client.device());

    let calls = Arc::new(calls::Calls::new(client.clone()));
    let (syncing, following) = (client.clone(), calls.clone());
    std::thread::spawn(move || follow(&syncing, &following));
    let (commands, inbox) = channel();
    let writing = client.clone();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let line = line.unwrap();
            let transaction = accept(&writing, &line);
            if commands.send((line, transaction)).is_err() {
                return;
            }
        }
    });
    for (line, transaction) in inbox {
        let (command, rest) = line.split_once(' ').unwrap_or((&line, ""));
        if let Err(e) = run(&client, &calls, command, rest, transaction) {
            println!("error: {e}");
        }
        if command == "logout" {
            return;
        }
    }
}

/// Store the text of a `send`. Returns its transaction.
fn accept(client: &Client, line: &str) -> Option<String> {
    let (number, text) = line.strip_prefix("send ")?.split_once(' ')?;
    let room = find(&client.rooms(), number)?.id.clone();
    let transaction = client.prepare_text(&room, text)?;
    match client.keep_text(&room, &transaction, text) {
        Ok(()) => println!("accepted {text}"),
        Err(e) => println!("not stored: {e}"),
    }
    Some(transaction)
}

fn find<'a>(rooms: &'a [RoomInfo], number: &str) -> Option<&'a RoomInfo> {
    let by_number = number.parse().ok().and_then(|n: usize| rooms.get(n));
    by_number.or_else(|| rooms.iter().find(|r| r.id == number))
}

fn follow(client: &Client, calls: &calls::Calls) {
    let mut verification = None;
    let mut trust = None;
    loop {
        if let Err(e) = client.sync(Duration::from_secs(20)) {
            println!("sync: {e}");
            std::thread::sleep(Duration::from_secs(1));
        }
        calls.synced();
        let keys = client.fetch_missing_keys();
        if let Err(e) = keys.and_then(|_| client.back_up_keys()) {
            println!("backup: {e}");
        }
        let now = client.verification();
        if now != verification {
            println!("verification: {now:?}");
            if let Some(Verification::Compare(numbers)) = &now {
                let names = numbers.map(|n| PICTURES[usize::from(n)].0);
                println!("pictures: {}", names.join(" "));
            }
            verification = now;
        }
        let now = Some((client.trust().ok(), client.has_backup()));
        if now != trust {
            println!("trust and backup: {now:?}");
            trust = now;
        }
    }
}

fn run(
    client: &Client,
    calls: &calls::Calls,
    command: &str,
    rest: &str,
    transaction: Option<String>,
) -> Result<()> {
    let rooms = client.rooms();
    let (number, text) = rest.split_once(' ').unwrap_or((rest, ""));
    match (command, find(&rooms, number)) {
        ("verify", _) => client.request_verification()?,
        ("accept", _) => client.accept_verification()?,
        ("same", _) => client.finish_verification(true)?,
        ("different", _) => client.finish_verification(false)?,
        ("recover", _) => client.recover(rest)?,
        ("chat", _) => {
            let user = ruma::UserId::parse(rest).unwrap();
            println!("{}", client.start_chat(&user)?);
        }
        ("rooms", _) => {
            for (i, room) in rooms.iter().enumerate() {
                println!(
                    "{i}: {:?} invited: {}, {}",
                    room.name, room.invited, room.id
                );
            }
        }
        ("join", Some(room)) => client.join(&room.id)?,
        ("send", Some(room)) => {
            println!("sending {text}");
            match transaction {
                Some(transaction) => client.deliver(&room.id, &transaction, text)?,
                None => client.send_text(&room.id, text)?,
            }
        }
        // After a restart.
        ("retry", Some(room)) => {
            let unsent: Option<Vec<_>> = client.with_room(&room.id, |room| {
                let failed = room.messages().iter();
                let failed = failed.filter(|m| m.state == SendState::Failed);
                failed.filter_map(|m| m.transaction.clone()).collect()
            });
            for transaction in unsent.unwrap_or_default() {
                if let Some(text) = client.retry_text(&room.id, &transaction) {
                    client.deliver(&room.id, &transaction, &text)?;
                }
            }
        }
        ("show", Some(room)) => {
            client.load_older(&room.id)?;
            client.with_room(&room.id, |room| {
                for message in room.messages() {
                    let state = match message.state {
                        SendState::Sent => String::new(),
                        state => format!(" {state:?}"),
                    };
                    println!("{}: {:?}{state}", message.sender, message.body);
                }
            });
        }
        ("call", Some(room)) => calls.join(&room.id, text)?,
        ("who", Some(room)) => calls.who(&room.id),
        ("media", _) => calls.media(rest)?,
        ("token", _) => calls.token()?,
        ("decline", _) => calls.decline()?,
        ("hangup", _) => calls.hang_up()?,
        ("logout", _) => client.logout()?,
        _ => println!("unknown command"),
    }
    println!("ok {command}");
    Ok(())
}
