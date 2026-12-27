//! "Do not disturb": the switch in the menu, and its icon on every page.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;

use p4m_sim::Sim;
use p4m_ui::slint::{Color, ComponentHandle, Image, ModelRc, SharedPixelBuffer, VecModel};
use p4m_ui::{
    App, Backlight, Battery, Call, CallCamera, CallStep, Chat, DoNotDisturb, KeyboardInput, Login,
    MessageRow, Nav, Network, Page, People, Person, Picture, PictureState, RoomRow, TrustLevel,
    Verify, VerifyStep, Viewer, Volume, Wifi, WifiStep,
};

/// The moon in `StatusArea` in crates/ui/ui/status.slint.
const AREA: (usize, usize, usize, usize) = (1240, 0, 40, 26);
/// The rest of it. The headings end with a line below that.
const BATTERY_AREA: (usize, usize, usize, usize) = (1240, 26, 40, 24);
const CAMERA_AREA: (usize, usize, usize, usize) = (1240, 50, 40, 25);
/// `Theme.bg`, #0f1318 in the colours of the glass.
const BACKGROUND: u16 = (0x0f >> 3) << 11 | (0x13 >> 2) << 5 | 0x18 >> 3;
const LONG: &str = "Ein sehr langer Name, der über die ganze Breite des Bildschirms geht \
                    und noch weiter, bis unter das kleine Symbol am rechten Rand";

/// What the firmware does at the start; `stored` is its NVS.
fn connect(app: &App, stored: &Rc<Cell<Option<bool>>>) {
    let quiet = app.global::<DoNotDisturb>();
    quiet.set_on(stored.get() == Some(true));
    let to = stored.clone();
    quiet.on_keep(move |on| to.set(Some(on)));
}

fn is_on(sim: &Sim) -> bool {
    sim.app.global::<DoNotDisturb>().get_on()
}

fn open_menu(sim: &Sim) {
    sim.app.global::<Nav>().set_page(Page::Chats);
    let chat = sim.app.global::<Chat>();
    chat.set_loaded(true);
    chat.set_account("@anna:example.org".into());
    chat.set_device("ABCDEFGH".into());
    chat.set_menu(true);
}

fn the_switch_is_kept(sim: &mut Sim) {
    let stored = Rc::new(Cell::new(None));
    connect(&sim.app, &stored);
    open_menu(sim);
    sim.update();
    assert!(!is_on(sim), "off by default");

    // The label, the text and the switch itself; next to the row is nothing.
    let y = 436.0;
    for (i, x) in [460.0, 800.0, 1200.0].into_iter().enumerate() {
        sim.tap(x, y);
        let on = i % 2 == 0;
        assert_eq!((is_on(sim), stored.get()), (on, Some(on)), "tap at {x}");
    }
    sim.tap(800.0, y + 40.0);
    sim.tap(420.0, y);
    assert_eq!(stored.get(), Some(true));
    let (backlight, volume) = (sim.app.global::<Backlight>(), sim.app.global::<Volume>());
    let levels = (backlight.get_percent(), volume.get_microphone());
    assert_eq!(levels, (80, 75), "the sliders above stay");
    drop((backlight, volume));

    // The next life of the device.
    sim.restart();
    assert!(!is_on(sim), "a new app without the settings");
    connect(&sim.app, &stored);
    assert!(is_on(sim));
    open_menu(sim);
    sim.update();
    sim.tap(800.0, y);
    assert_eq!((is_on(sim), stored.get()), (false, Some(false)));
}

fn rooms() -> ModelRc<RoomRow> {
    let row = |id: &str, name: &str, initials: &str, unread| RoomRow {
        id: id.into(),
        name: name.into(),
        initials: initials.into(),
        disc: Color::from_rgb_u8(0x36, 0x8b, 0xd6),
        preview: "Bis morgen!".into(),
        time: "14:03".into(),
        unread,
        invited: false,
    };
    ModelRc::new(VecModel::from(vec![
        row("1", "Anna Berger", "AB", 2),
        row("2", "Weihnachten 🎄", "W", 0),
        row("3", LONG, "ES", 0),
    ]))
}

fn messages() -> ModelRc<MessageRow> {
    let rows = (0..14).map(|i| MessageRow {
        text: if i % 3 == 0 { LONG } else { "Hallo!" }.into(),
        note: "14:03".into(),
        own: i % 2 == 0,
        ..Default::default()
    });
    ModelRc::new(VecModel::from(rows.collect::<Vec<_>>()))
}

/// Brings one page to the screen.
type Open = fn(&mut Sim);

fn wifi(sim: &Sim, step: WifiStep) {
    sim.app.global::<Nav>().set_page(Page::Wifi);
    let wifi = sim.app.global::<Wifi>();
    // With all buttons that the heading can have.
    wifi.set_can_close(true);
    wifi.set_ssid(LONG.into());
    wifi.set_ip("192.168.0.120".into());
    wifi.set_error("Zugriff abgelehnt, bitte Passwort prüfen".into());
    wifi.set_setup_ap("matrix-9CDE-setup".into());
    let network = |ssid: &str, rssi, secure| Network {
        ssid: ssid.into(),
        rssi,
        secure,
    };
    wifi.set_networks(ModelRc::new(VecModel::from(vec![
        network("Zuhause", -48, true),
        network("Café Gäste", -70, false),
        network(LONG, -84, true),
    ])));
    wifi.set_step(step);
}

fn chat(sim: &Sim) -> Chat<'_> {
    sim.app.global::<Nav>().set_page(Page::Chats);
    let chat = sim.app.global::<Chat>();
    chat.set_loaded(true);
    chat.set_menu(false);
    chat.set_rooms(rooms());
    chat.set_room("".into());
    chat.set_title(LONG.into());
    chat.set_encrypted(true);
    chat.set_invited(false);
    chat.set_messages(messages());
    chat.set_failure("".into());
    chat
}

fn verify(sim: &Sim, step: VerifyStep) {
    sim.app.global::<Nav>().set_page(Page::Verify);
    let verify = sim.app.global::<Verify>();
    let picture = Picture {
        emoji: "🐶".into(),
        name: "Hund".into(),
    };
    verify.set_pictures(ModelRc::new(VecModel::from(vec![picture; 7])));
    verify.set_step(step);
}

fn call(sim: &Sim, step: CallStep) {
    chat(sim).set_room("1".into());
    let call = sim.app.global::<Call>();
    call.set_name(LONG.into());
    call.set_others(LONG.into());
    call.set_news(LONG.into());
    call.set_state(LONG.into());
    call.set_duration("1:03:05".into());
    call.set_small(false);
    call.set_picture(false);
    call.set_camera(CallCamera::Off);
    call.set_with_video(false);
    call.set_step(step);
}

fn video(sim: &Sim, step: CallStep, picture: bool, camera: CallCamera) {
    call(sim, step);
    let call = sim.app.global::<Call>();
    call.set_picture(picture);
    call.set_camera(camera);
}

const PAGES: [(&str, Open); 46] = [
    ("video-incoming", |sim| {
        call(sim, CallStep::Incoming);
        sim.app.global::<Call>().set_with_video(true);
    }),
    ("video-later", |sim| {
        video(sim, CallStep::Calling, false, CallCamera::Later)
    }),
    ("video-both", |sim| {
        video(sim, CallStep::Talking, true, CallCamera::On)
    }),
    ("video-only-theirs", |sim| {
        video(sim, CallStep::Talking, true, CallCamera::Off)
    }),
    ("video-only-ours", |sim| {
        video(sim, CallStep::Talking, false, CallCamera::On)
    }),
    ("video-interrupted", |sim| {
        video(sim, CallStep::Interrupted, true, CallCamera::On)
    }),
    ("video-small", |sim| {
        video(sim, CallStep::Talking, true, CallCamera::On);
        sim.app.global::<Call>().set_small(true);
    }),
    ("call-incoming", |sim| call(sim, CallStep::Incoming)),
    ("call-calling", |sim| call(sim, CallStep::Calling)),
    ("call-waiting", |sim| call(sim, CallStep::Waiting)),
    ("call-connecting", |sim| call(sim, CallStep::Connecting)),
    ("call-talking", |sim| call(sim, CallStep::Talking)),
    ("call-interrupted", |sim| call(sim, CallStep::Interrupted)),
    ("call-over", |sim| call(sim, CallStep::Over)),
    ("call-small", |sim| {
        call(sim, CallStep::Talking);
        sim.app.global::<Call>().set_small(true);
    }),
    ("call-in-room", |sim| {
        chat(sim).set_room("1".into());
        sim.app.global::<Call>().set_in_room(2);
    }),
    ("wifi-scan", |sim| wifi(sim, WifiStep::Scan)),
    ("wifi-list", |sim| wifi(sim, WifiStep::List)),
    ("wifi-password", |sim| wifi(sim, WifiStep::Password)),
    ("wifi-code", |sim| wifi(sim, WifiStep::Code)),
    ("wifi-connecting", |sim| wifi(sim, WifiStep::Connecting)),
    ("wifi-success", |sim| wifi(sim, WifiStep::Success)),
    ("wifi-failure", |sim| wifi(sim, WifiStep::Failure)),
    ("login", |sim| {
        sim.app.global::<Nav>().set_page(Page::Login);
        sim.app.global::<Login>().set_busy(false);
    }),
    ("login-busy", |sim| {
        sim.app.global::<Nav>().set_page(Page::Login);
        sim.app.global::<Login>().set_busy(true);
    }),
    ("chats-loading", |sim| chat(sim).set_loaded(false)),
    ("chats", |sim| {
        chat(sim);
    }),
    ("chat", |sim| chat(sim).set_room("1".into())),
    ("chat-keyboard", |sim| {
        chat(sim).set_room("1".into());
        sim.update();
        sim.tap(800.0, 680.0);
    }),
    ("chat-failure", |sim| {
        let chat = chat(sim);
        chat.set_room("1".into());
        chat.set_failure(LONG.into());
    }),
    ("chat-invited", |sim| {
        let chat = chat(sim);
        chat.set_room("1".into());
        chat.set_invited(true);
    }),
    // As wide as they get.
    ("chat-picture", |sim| {
        chat(sim).set_room("1".into());
        let viewer = sim.app.global::<Viewer>();
        let white = p4m_ui::slint::Rgb8Pixel::new(255, 255, 255);
        let (width, height) = p4m_app::pictures::LARGE;
        let mut pixels = SharedPixelBuffer::new(width, height);
        pixels.make_mut_slice().fill(white);
        viewer.set_pixels(Image::from_rgb8(pixels));
        viewer.set_state(PictureState::Ready);
        viewer.set_shown(true);
    }),
    ("chat-picture-failed", |sim| {
        chat(sim).set_room("1".into());
        let viewer = sim.app.global::<Viewer>();
        viewer.set_hint("Dieses Bildformat kann das Gerät nicht anzeigen".into());
        viewer.set_state(PictureState::Failed);
        viewer.set_shown(true);
    }),
    ("menu", |sim| {
        chat(sim);
        let verify = sim.app.global::<Verify>();
        verify.set_trust(TrustLevel::Verified);
        verify.set_backup(true);
        open_menu(sim);
    }),
    ("menu-logout", |sim| {
        chat(sim);
        open_menu(sim);
        sim.update();
        sim.tap(620.0, 226.0);
    }),
    // The longest text above the switch.
    ("menu-no-identity", |sim| {
        chat(sim);
        sim.app.global::<Verify>().set_trust(TrustLevel::NoIdentity);
        open_menu(sim);
    }),
    ("verify-choose", |sim| verify(sim, VerifyStep::Choose)),
    ("verify-key", |sim| verify(sim, VerifyStep::Key)),
    ("verify-opening", |sim| verify(sim, VerifyStep::Opening)),
    ("verify-asked", |sim| verify(sim, VerifyStep::Asked)),
    ("verify-waiting", |sim| verify(sim, VerifyStep::Waiting)),
    ("verify-compare", |sim| verify(sim, VerifyStep::Compare)),
    ("verify-done", |sim| verify(sim, VerifyStep::Done)),
    ("verify-stopped", |sim| verify(sim, VerifyStep::Stopped)),
    ("people", |sim| {
        sim.app.global::<Nav>().set_page(Page::People);
    }),
    ("people-found", |sim| {
        sim.app.global::<Nav>().set_page(Page::People);
        let person = Person {
            user: "@ben:example.org".into(),
            name: LONG.into(),
        };
        let people = sim.app.global::<People>();
        people.set_found(ModelRc::new(VecModel::from(vec![person; 3])));
    }),
];

fn the_icons_are_at_the_same_place_on_every_page(sim: &mut Sim) {
    let mut icon = None;
    let mut battery = None;
    for (name, open) in PAGES {
        // Fresh, so that nothing is left of the page before.
        sim.app.global::<Nav>().set_page(Page::Login);
        sim.app.global::<Call>().set_step(CallStep::None);
        sim.app.global::<Call>().set_in_room(0);
        sim.app.global::<Viewer>().set_shown(false);
        sim.update();
        open(sim);
        sim.app.global::<DoNotDisturb>().set_on(false);
        sim.draw();
        let off = sim.area(AREA);
        let camera = sim.area(CAMERA_AREA);
        let lit = camera.iter().filter(|&&p| p != BACKGROUND).count();
        let is_on = {
            let call = sim.app.global::<Call>();
            call.get_step() != CallStep::None && call.get_camera() == CallCamera::On
        };
        assert_eq!(lit > 100, is_on, "{name}: {lit} pixels for the camera");
        assert!(is_on || lit == 0, "{name} uses the place of the camera");
        assert!(
            off.iter().all(|&p| p == BACKGROUND),
            "{name} uses the status area"
        );
        let empty = sim.area(BATTERY_AREA);
        assert!(
            empty.iter().all(|&p| p == BACKGROUND),
            "{name} uses the place of the battery"
        );
        sim.app.global::<Battery>().set_percent(65);
        sim.app.global::<DoNotDisturb>().set_on(true);
        sim.shoot(&format!("dnd-{name}"));
        let shown = sim.area(BATTERY_AREA);
        assert!(shown != empty, "{name}: no battery");
        assert!(
            *battery.get_or_insert_with(|| shown.clone()) == shown,
            "{name}: another battery"
        );
        sim.app.global::<Battery>().set_percent(-1);
        let on = sim.area(AREA);
        let lit = on.iter().filter(|&&p| p != BACKGROUND).count();
        assert!((100..400).contains(&lit), "{name}: {lit} pixels");
        assert!(*icon.get_or_insert_with(|| on.clone()) == on, "{name}");
        sim.app.global::<DoNotDisturb>().set_on(false);
        // Drawn over by what is below, without help.
        sim.update();
        assert!(sim.area(AREA) == off, "{name}: something is left");
        assert!(sim.area(BATTERY_AREA) == empty, "{name}: something is left");
    }
}

/// Every number fits, and it changes its colour when it is time to charge.
fn the_battery_can_be_read(sim: &mut Sim) {
    chat(sim).set_room("1".into());
    let mut looks = Vec::new();
    for percent in (0..=100).step_by(5) {
        sim.app.global::<Battery>().set_percent(percent);
        if [0, 10, 20, 50, 100].contains(&percent) {
            sim.shoot(&format!("battery-{percent}"));
        }
        sim.draw();
        let look = sim.area(BATTERY_AREA);
        assert!(!looks.contains(&look), "{percent} looks like another one");
        looks.push(look);
        // Not beyond its place.
        for beside in [AREA, CAMERA_AREA, (1236, 26, 4, 24)] {
            let clean = sim.area(beside).iter().all(|&p| p == BACKGROUND);
            assert!(clean, "{percent}: something at {beside:?}");
        }
    }
    sim.app.global::<Battery>().set_percent(-1);
}

fn the_icon_lets_touches_through(sim: &mut Sim) {
    sim.app.global::<DoNotDisturb>().set_on(true);
    let pressed = Rc::new(Cell::new(0));
    let keys = sim.app.global::<KeyboardInput>();
    let count = pressed.clone();
    keys.on_key(move |_| count.set(count.get() + 1));
    drop(keys);
    chat(sim).set_room("1".into());
    sim.update();
    let key = |sim: &mut Sim| {
        sim.tap(640.0, 450.0);
        pressed.take()
    };
    sim.tap(800.0, 680.0);
    assert_eq!(key(sim), 1, "the keyboard is open");
    // Touching the heading of a chat puts the keyboard away, below the icon too.
    sim.tap(1260.0, 20.0);
    assert_eq!(key(sim), 0, "the keyboard is gone");
}

/// One test, because there can only be one simulator in a process.
#[test]
fn do_not_disturb() {
    let shots = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/shots");
    let mut sim = Sim::new(&shots);
    the_switch_is_kept(&mut sim);
    the_icons_are_at_the_same_place_on_every_page(&mut sim);
    the_battery_can_be_read(&mut sim);
    the_icon_lets_touches_through(&mut sim);
}
