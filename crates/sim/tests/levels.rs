//! The sliders in the menu, and the time until the display sleeps.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use p4m_sim::Sim;
use p4m_ui::slint::ComponentHandle;
use p4m_ui::{AutoSleep, Backlight, Chat, Nav, Page, Volume};

fn menu() -> Sim {
    let shots = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/shots");
    let sim = Sim::new(&shots);
    sim.app.global::<Nav>().set_page(Page::Chats);
    let chat = sim.app.global::<Chat>();
    chat.set_loaded(true);
    chat.set_account("@anna:example.org".into());
    chat.set_device("ABCDEFGH".into());
    chat.set_menu(true);
    drop(chat);
    sim
}

fn the_brightness_follows_the_finger_and_is_kept_once(sim: &mut Sim) {
    let slider = sim.app.global::<Backlight>();
    let (shown, kept) = (
        Rc::new(RefCell::new(Vec::new())),
        Rc::new(RefCell::new(Vec::new())),
    );
    let to = shown.clone();
    slider.on_show(move |percent| to.borrow_mut().push(percent));
    let to = kept.clone();
    slider.on_keep(move |percent| to.borrow_mut().push(percent));
    drop(slider);
    sim.shoot("brightness-1");

    // Far beyond the left end: dark, but not off.
    let y = 256.0;
    sim.drag((1000.0, y), (410.0, y));
    let steps = shown.take();
    assert!(steps.len() > 5, "{steps:?}");
    assert!(steps.is_sorted_by(|a, b| a > b), "{steps:?}");
    assert_eq!(steps.last(), Some(&5));
    assert_eq!(kept.take(), [5]);
    assert_eq!(sim.app.global::<Backlight>().get_percent(), 5);
    sim.shoot("brightness-2-dark");

    sim.drag((700.0, y), (1279.0, y));
    assert_eq!(shown.take().last(), Some(&100));
    assert_eq!(kept.take(), [100]);

    // A tap is enough, and the slider still follows the value afterwards.
    sim.tap(850.0, y);
    let percent = sim.app.global::<Backlight>().get_percent();
    assert!((30..80).contains(&percent), "{percent}");
    assert_eq!(kept.take(), [percent]);
    assert!(!sim.app.global::<Backlight>().get_held());
}

fn speaker_and_microphone_have_their_own_volume(sim: &mut Sim) {
    let brightness = sim.app.global::<Backlight>().get_percent();
    let calls = Rc::new(RefCell::new(Vec::new()));
    let volume = sim.app.global::<Volume>();
    let to = calls.clone();
    volume.on_keep_speaker(move |percent| to.borrow_mut().push(("speaker", percent)));
    let to = calls.clone();
    volume.on_keep_microphone(move |percent| to.borrow_mut().push(("microphone", percent)));
    drop(volume);

    // Both can be switched off, unlike the backlight.
    sim.drag((900.0, 316.0), (410.0, 316.0));
    assert_eq!(calls.take(), [("speaker", 0)]);
    sim.drag((900.0, 376.0), (1279.0, 376.0));
    assert_eq!(calls.take(), [("microphone", 100)]);
    sim.shoot("volume-1");
    sim.drag((900.0, 376.0), (410.0, 376.0));
    assert_eq!(calls.take(), [("microphone", 0)]);
    let volume = sim.app.global::<Volume>();
    assert_eq!((volume.get_speaker(), volume.get_microphone()), (0, 0));
    assert_eq!(sim.app.global::<Backlight>().get_percent(), brightness);
}

fn the_time_until_the_sleep_is_kept(sim: &mut Sim) {
    let sleep = sim.app.global::<AutoSleep>();
    assert_eq!(sleep.get_minutes(), 5, "without a setting");
    let kept = Rc::new(RefCell::new(Vec::new()));
    let to = kept.clone();
    sleep.on_keep(move |minutes| to.borrow_mut().push(minutes));
    drop(sleep);
    sim.shoot("auto-sleep-1");
    // From the first to the last; 0 is never.
    let y = 506.0;
    for i in 0..7 {
        sim.tap(664.0 + 89.0 * i as f32, y);
        let minutes = sim.app.global::<AutoSleep>().get_minutes();
        assert_eq!(kept.borrow().last(), Some(&minutes));
    }
    assert_eq!(kept.take(), [1, 2, 5, 10, 30, 60, 0]);
    sim.shoot("auto-sleep-2-never");
    // The label is no button.
    sim.tap(480.0, y);
    assert!(kept.take().is_empty());
}

/// One test, because there can only be one simulator in a process.
#[test]
fn levels() {
    let mut sim = menu();
    the_brightness_follows_the_finger_and_is_kept_once(&mut sim);
    speaker_and_microphone_have_their_own_volume(&mut sim);
    the_time_until_the_sleep_is_kept(&mut sim);
}
