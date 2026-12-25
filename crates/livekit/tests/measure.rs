//! How much memory and time a call needs. Without Opus and without pictures being made.
//!
//!   ../testserver/up.sh
//!   cargo test --release -p p4m-livekit --features pc --test measure -- --ignored --nocapture

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use common::{env, picture, room, token};
use p4m_livekit::pc;
use p4m_livekit::run::Call;
use p4m_livekit::session::{Event, Kind, Session, Side};
use serde_json::json;

struct Counting;

static USED: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let used = USED.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        MOST.fetch_max(used, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, memory: *mut u8, layout: Layout) {
        USED.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(memory, layout) }
    }
}

#[global_allocator]
static MEMORY: Counting = Counting;

const TIME: Duration = Duration::from_secs(20);

/// The time that the thread of a session has worked.
fn worked(call: &Call) -> Duration {
    let (sender, time) = channel();
    call.with(move |_, _| {
        let text = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap();
        let nanos = text.split(' ').next().unwrap().parse().unwrap();
        let _ = sender.send(Duration::from_nanos(nanos));
    });
    time.recv().expect("the call is over")
}

fn wait_until_up(call: &Call, side: Side) {
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        let (sender, up) = channel();
        call.with(move |s, _| {
            let _ = sender.send(s.is_up(side));
        });
        if up.recv().expect("the call is over") {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("{side:?} does not get through");
}

fn join(room: &str, name: &str, prepare: impl FnOnce(&mut Session)) -> Call {
    let may = json!({"room": room, "roomJoin": true, "canPublish": true, "canSubscribe": true});
    let server = format!("ws://{}:17880", env("HOST_IP"));
    let mut session = Session::new(&server, &token(name, may), true, Instant::now());
    prepare(&mut session);
    Call::start(pc::net(), session, |session, event| {
        if let Event::Track(track) = event
            && track.kind == Kind::Video
        {
            session.watch(&track.id, true);
        }
    })
}

fn kb(bytes: usize) -> usize {
    bytes.div_ceil(1024)
}

#[test]
#[ignore = "needs testserver/up.sh"]
fn memory_and_time() {
    let room = room("measure");
    let before = USED.load(Ordering::Relaxed);
    let ben = join(&room, "ben", |s| {
        s.publish(Kind::Audio, (0, 0));
        s.publish(Kind::Video, (128, 96));
        s.set_own_key(0, &[1; 32]);
    });
    wait_until_up(&ben, Side::Send);
    println!("connecting to send: {:?}", worked(&ben));
    let sender = ben.clone();
    std::thread::spawn(move || {
        let start = Instant::now();
        for i in 0..60 * 50 {
            let time = Duration::from_millis(20) * i;
            // 32 kbit/s of sound, and about 480 kbit/s of video.
            sender.with(move |s, now| s.send_sound(&[0x78; 80], time, -20, now));
            if i % 3 == 0 {
                sender.with(move |s, now| s.send_picture(&picture(i / 3), time, now));
            }
            std::thread::sleep((start + time).saturating_duration_since(Instant::now()));
        }
    });
    // Until the buffers for sending again are full.
    std::thread::sleep(Duration::from_secs(8));
    let one = USED.load(Ordering::Relaxed);
    println!("sender: {} KB", kb(one - before));

    MOST.store(one, Ordering::Relaxed);
    let anna = join(&room, "anna", |s| s.set_key("ben", 0, &[1; 32]));
    wait_until_up(&anna, Side::Receive);
    println!("connecting to receive: {:?}", worked(&anna));
    std::thread::sleep(Duration::from_secs(8));
    println!("receiver: {} KB", kb(USED.load(Ordering::Relaxed) - one));
    println!(
        "receiver at most: {} KB",
        kb(MOST.load(Ordering::Relaxed) - one)
    );

    let start = [&ben, &anna].map(worked);
    std::thread::sleep(TIME);
    for ((name, call), start) in [("sender", &ben), ("receiver", &anna)]
        .into_iter()
        .zip(start)
    {
        let share = (worked(call) - start).as_secs_f64() / TIME.as_secs_f64();
        println!("{name}: {:.2} ms in a second", share * 1000.0);
    }
    for call in [ben, anna] {
        call.with(|s, _| s.leave());
    }
}
