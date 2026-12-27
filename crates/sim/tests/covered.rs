//! What a call covers must not be drawn. On the board that takes time from the video.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use p4m_sim::Sim;
use p4m_ui::slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use p4m_ui::{
    Call, CallCamera, CallStep, Chat, Login, MessageRow, Nav, Page, People, PictureState, RoomRow,
    Verify, VerifyStep, Viewer, Wifi, WifiStep,
};

const COMPOSER: (f32, f32) = (800.0, 680.0);

/// The main loop of the firmware, for so long. Returns the sizes of what was drawn.
fn run(sim: &mut Sim, millis: u64) -> Vec<(u32, u32)> {
    sim.drawn.clear();
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(millis) {
        sim.update();
        std::thread::sleep(Duration::from_millis(5));
    }
    std::mem::take(&mut sim.drawn)
}

fn call(sim: &Sim, step: CallStep, video: bool) {
    let call = sim.app.global::<Call>();
    call.set_small(false);
    call.set_name("Anna".into());
    call.set_picture(video);
    call.set_camera(if video {
        CallCamera::On
    } else {
        CallCamera::Off
    });
    call.set_step(step);
}

fn show(sim: &Sim, page: Page) {
    sim.app.global::<Nav>().set_page(page);
}

fn chats(sim: &Sim) {
    let chat = sim.app.global::<Chat>();
    let room = RoomRow {
        id: "!a".into(),
        name: "Anna".into(),
        ..Default::default()
    };
    let message = |i| MessageRow {
        text: format!("Nachricht {i}").into(),
        ..Default::default()
    };
    let mut messages: Vec<_> = (0..20).map(message).collect();
    messages.push(MessageRow {
        id: "$own".into(),
        editable: true,
        text: "Bis morgen".into(),
        own: true,
        ..Default::default()
    });
    chat.on_text_of(|_| "Bis morgen".into());
    chat.set_loaded(true);
    chat.set_rooms(ModelRc::new(VecModel::from(vec![room])));
    chat.set_messages(ModelRc::new(VecModel::from(messages)));
    chat.set_title("Anna".into());
    chat.set_room("!a".into());
    show(sim, Page::Chats);
}

/// Each kind of call page over what is there now.
fn cover(sim: &mut Sim, what: &str, failed: &mut Vec<String>) {
    for (step, video) in [
        (CallStep::Incoming, false),
        (CallStep::Talking, false),
        (CallStep::Talking, true),
    ] {
        call(sim, step, video);
        // The page itself, and what follows from it.
        run(sim, 300);
        let drawn = run(sim, 1600);
        if let Some(first) = drawn.first() {
            let times = drawn.len();
            failed.push(format!(
                "{what}, {step:?}, video {video}: {times} times, first {first:?}"
            ));
        }
        call(sim, CallStep::None, false);
        run(sim, 100);
    }
}

/// The text is still there and goes on where it ended, and so is the place in the chat.
fn all_is_as_before(sim: &mut Sim) {
    let sent = Rc::new(RefCell::new(Vec::new()));
    let to = sent.clone();
    let send = move |text: SharedString| to.borrow_mut().push(text);
    sim.app.global::<Chat>().on_send(send);
    sim.tap(COMPOSER.0, COMPOSER.1);
    sim.type_text(" komme");
    sim.accept();
    assert_eq!(sent.take(), ["Hallo Anna, ich komme"]);
    // The heading closes the keyboard.
    sim.tap(700.0, 38.0);
    run(sim, 100);

    sim.drag((800.0, 200.0), (800.0, 500.0));
    run(sim, 1000);
    let messages = (400, 80, 880, 540);
    let before = sim.area(messages);
    call(sim, CallStep::Talking, true);
    run(sim, 300);
    assert!(sim.area(messages) != before, "the call covers it");
    call(sim, CallStep::None, false);
    run(sim, 300);
    assert!(sim.area(messages) == before, "another place");
}

fn editing_goes_on(sim: &mut Sim, failed: &mut Vec<String>) {
    let saved = Rc::new(RefCell::new(Vec::new()));
    let to = saved.clone();
    sim.app.global::<Chat>().on_save(move |_, text| {
        to.borrow_mut().push(text);
        true
    });
    // To the end of the conversation, and "Bearbeiten" of the last message.
    sim.drag((700.0, 500.0), (700.0, 200.0));
    run(sim, 1500);
    sim.tap(1200.0, 600.0);
    run(sim, 100);
    sim.tap(1006.0, 586.0);
    sim.type_text(" um");
    cover(sim, "editing a message", failed);
    sim.tap(COMPOSER.0, COMPOSER.1);
    sim.type_text(" acht");
    sim.accept();
    assert_eq!(saved.take(), ["Bis morgen um acht"]);
}

/// One test, because there can only be one simulator in a process.
#[test]
fn nothing_below_a_call_is_drawn() {
    let shots = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/shots");
    let mut sim = Sim::new(&shots);
    let mut failed = Vec::new();

    chats(&sim);
    run(&mut sim, 300);
    sim.tap(COMPOSER.0, COMPOSER.1);
    sim.type_text("Hallo Anna, ich");
    let open = run(&mut sim, 1600);
    println!("without a call: {open:?}");
    assert!((2..=5).contains(&open.len()), "the cursor blinks");
    sim.shoot("covered-1-keyboard");
    cover(&mut sim, "the keyboard", &mut failed);
    sim.shoot("covered-2-after-the-call");
    all_is_as_before(&mut sim);

    editing_goes_on(&mut sim, &mut failed);

    sim.app.global::<Chat>().set_loaded(false);
    cover(&mut sim, "chats that load", &mut failed);
    sim.app.global::<Chat>().set_loaded(true);

    sim.app.global::<Viewer>().set_state(PictureState::Loading);
    sim.app.global::<Viewer>().set_shown(true);
    cover(&mut sim, "a picture that loads", &mut failed);
    sim.app.global::<Viewer>().set_shown(false);

    sim.app.global::<Verify>().set_step(VerifyStep::Waiting);
    show(&sim, Page::Verify);
    cover(&mut sim, "waiting for a verification", &mut failed);
    sim.app.global::<Verify>().set_step(VerifyStep::Key);
    cover(&mut sim, "typing the key", &mut failed);

    sim.app.global::<People>().set_busy(true);
    show(&sim, Page::People);
    cover(&mut sim, "looking for people", &mut failed);

    sim.app.global::<Wifi>().set_step(WifiStep::Connecting);
    show(&sim, Page::Wifi);
    cover(&mut sim, "joining a WiFi", &mut failed);
    sim.app.global::<Wifi>().set_step(WifiStep::Password);
    cover(&mut sim, "typing the WiFi password", &mut failed);

    sim.app.global::<Login>().set_busy(true);
    show(&sim, Page::Login);
    cover(&mut sim, "logging in", &mut failed);

    assert!(failed.is_empty(), "drawn below a call: {failed:#?}");
}
