//! Editing and deleting our own messages: what a finger can do on the screen.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use p4m_sim::Sim;
use p4m_ui::slint::{ComponentHandle, Image, Model, ModelRc, SharedPixelBuffer, VecModel};
use p4m_ui::{Chat, ChatPicture, MessageRow, Nav, Page, PictureState, RoomRow, Viewer};

const LONG: &str = "Den ganzen Text kann man ändern, auch am Anfang, und nicht nur das Ende von \
                    dem, was in eine einzige Zeile passt.\nZeilen bleiben Zeilen.";

fn message(id: &str, text: &str) -> MessageRow {
    MessageRow {
        id: id.into(),
        editable: true,
        text: text.into(),
        note: "14:03".into(),
        own: !id.is_empty(),
        ..Default::default()
    }
}

fn show(sim: &Sim, messages: Vec<MessageRow>) -> Rc<VecModel<MessageRow>> {
    sim.app.global::<Nav>().set_page(Page::Chats);
    let chat = sim.app.global::<Chat>();
    let room = RoomRow {
        id: "!a".into(),
        name: "Anna".into(),
        ..Default::default()
    };
    let messages = Rc::new(VecModel::from(messages));
    chat.set_loaded(true);
    chat.set_rooms(ModelRc::new(VecModel::from(vec![room])));
    chat.set_messages(ModelRc::from(messages.clone()));
    chat.set_title("Anna".into());
    chat.set_room("!a".into());
    messages
}

const LAST: (f32, f32) = (1200.0, 600.0);
/// The buttons of the last message.
const EDIT: (f32, f32) = (1006.0, 586.0);
const DELETE: (f32, f32) = (1180.0, 586.0);
const COMPOSER: (f32, f32) = (800.0, 680.0);

struct Test {
    sim: Sim,
    rows: Rc<VecModel<MessageRow>>,
    done: Rc<RefCell<Vec<String>>>,
    /// The answer to the next text that is saved.
    works: Rc<Cell<bool>>,
}

impl Test {
    fn new() -> Self {
        let shots = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/shots");
        let sim = Sim::new(&shots);
        let done = Rc::new(RefCell::new(Vec::new()));
        let works = Rc::new(Cell::new(true));
        let rows = show(&sim, Vec::new());
        let chat = sim.app.global::<Chat>();
        let source = rows.clone();
        chat.on_text_of(move |id| source.iter().find(|m| m.id == id).unwrap().text);
        let (to, answer) = (done.clone(), works.clone());
        chat.on_save(move |id, text| {
            to.borrow_mut().push(format!("save {id} {text}"));
            answer.get()
        });
        let to = done.clone();
        chat.on_delete(move |id| to.borrow_mut().push(format!("delete {id}")));
        let to = done.clone();
        chat.on_send(move |text| to.borrow_mut().push(format!("send {text}")));
        let to = done.clone();
        sim.app
            .global::<Viewer>()
            .on_open(move |key| to.borrow_mut().push(format!("view {key}")));
        drop(chat);
        Self {
            sim,
            rows,
            done,
            works,
        }
    }

    fn show(&mut self, messages: Vec<MessageRow>) {
        self.rows.set_vec(messages);
        self.wait(100);
    }

    fn wait(&mut self, millis: u64) {
        for _ in 0..millis / 10 {
            std::thread::sleep(Duration::from_millis(10));
            self.sim.update();
        }
    }

    fn tap(&mut self, (x, y): (f32, f32)) {
        self.sim.tap(x, y);
        // The place in the conversation follows with the next pictures.
        self.wait(50);
    }

    /// What reached the app since the last time.
    fn done(&self) -> Vec<String> {
        self.done.take()
    }

    /// The conversation, without the headings and the field below.
    fn picture(&mut self) -> Vec<u16> {
        self.sim.draw();
        self.sim.area((400, 80, 880, 560))
    }

    /// How many pixels have this colour, in a part of the screen.
    fn count(&mut self, color: (u16, u16, u16), area: (usize, usize, usize, usize)) -> usize {
        self.sim.draw();
        let color = (color.0 >> 3) << 11 | (color.1 >> 2) << 5 | color.2 >> 3;
        self.sim.area(area).iter().filter(|p| **p == color).count()
    }
}

/// `Theme.accent`: the frame around the message that is edited, for example.
const ACCENT: (u16, u16, u16) = (0x0d, 0xbd, 0x8b);
const DANGER: (u16, u16, u16) = (0xe5, 0x48, 0x4d);

/// One test, because there can only be one simulator in a process.
#[test]
fn messages_are_edited_and_deleted_by_touch() {
    let mut test = Test::new();
    the_buttons_come_and_go(&mut test);
    nothing_is_deleted_by_accident(&mut test);
    a_text_gets_another_one(&mut test);
    a_refused_text_is_not_lost(&mut test);
    a_long_text_can_be_corrected_anywhere(&mut test);
    pictures_have_to_be_held(&mut test);
    what_is_changed_stays_in_view(&mut test);
    another_chat_ends_it(&mut test);
}

fn conversation() -> Vec<MessageRow> {
    vec![
        message("", "Hallo!"),
        message("$1", "Wann kommst du?"),
        message("", "Um acht"),
        message("$2", "Bis morgen"),
    ]
}

fn the_buttons_come_and_go(test: &mut Test) {
    test.show(conversation());
    let before = test.picture();
    // Those of somebody else.
    test.tap((450.0, 530.0));
    assert!(test.picture() == before, "not our message");
    test.tap(LAST);
    let last = test.picture();
    assert!(last != before);
    test.sim.shoot("edit-1-buttons");
    // Again, beside it, and another one.
    test.tap((1200.0, 510.0));
    assert!(test.picture() == before, "a second touch");
    test.tap(LAST);
    test.tap((700.0, 200.0));
    assert!(test.picture() == before, "a touch beside it");
    // The one above.
    test.tap((1200.0, 460.0));
    let first = test.picture();
    assert!(first != before && first != last);
    test.tap((700.0, 200.0));
    // Somebody deletes it on another device, or it is on its way.
    test.tap(LAST);
    let row = test.rows.row_data(3).unwrap();
    let gone = MessageRow {
        id: "".into(),
        ..row.clone()
    };
    test.rows.set_row_data(3, gone);
    assert!(test.picture() == before);
    test.rows.set_row_data(3, row);
    test.tap((700.0, 200.0));
    assert_eq!(test.done(), [""; 0]);
}

fn nothing_is_deleted_by_accident(test: &mut Test) {
    test.show(conversation());
    let before = test.picture();
    test.tap(LAST);
    test.tap(DELETE);
    test.sim.shoot("edit-2-sure");
    assert!(test.count(DANGER, (900, 540, 200, 90)) > 5000);
    test.tap(DELETE);
    assert!(test.picture() == before, "the second touch is a no");
    assert_eq!(test.done(), [""; 0]);
    // It asks again.
    test.tap(LAST);
    test.tap(DELETE);
    test.tap(EDIT);
    assert_eq!(test.done(), ["delete $2"]);
    assert!(test.picture() == before);
}

fn a_text_gets_another_one(test: &mut Test) {
    test.show(conversation());
    // This is not finished, and stays.
    test.tap(COMPOSER);
    test.sim.type_text("Und noch");
    test.tap((800.0, 38.0));
    test.tap(LAST);
    test.tap(EDIT);
    test.sim.type_text(" um acht");
    test.wait(50);
    test.sim.shoot("edit-3-typing");
    test.sim.accept();
    test.wait(50);
    assert_eq!(test.done(), ["save $2 Bis morgen um acht"]);
    test.sim.shoot("edit-4-afterwards");
    test.tap(COMPOSER);
    test.sim.type_text(" was");
    test.sim.accept();
    assert_eq!(test.done(), ["send Und noch was"]);
    test.tap((800.0, 38.0));

    // With the button, and not at all.
    test.tap(LAST);
    test.tap(EDIT);
    test.sim.type_text("!");
    test.tap((1234.0, 364.0));
    assert_eq!(test.done(), ["save $2 Bis morgen!"]);
    let before = test.picture();
    test.tap(LAST);
    test.tap(EDIT);
    test.sim.type_text("?");
    test.tap((1234.0, 304.0));
    assert_eq!(test.done(), [""; 0]);
    assert!(test.picture() == before, "the keyboard is away as well");
}

fn a_refused_text_is_not_lost(test: &mut Test) {
    test.show(conversation());
    test.works.set(false);
    test.tap(LAST);
    test.tap(EDIT);
    test.sim.type_text(" früh");
    test.sim.accept();
    test.sim.type_text(" um sechs");
    test.works.set(true);
    test.sim.accept();
    test.wait(50);
    let expected = [
        "save $2 Bis morgen früh",
        "save $2 Bis morgen früh um sechs",
    ];
    assert_eq!(test.done(), expected);
}

fn a_long_text_can_be_corrected_anywhere(test: &mut Test) {
    test.show(vec![message("", "Hallo!"), message("$long", LONG)]);
    test.tap(LAST);
    test.tap(EDIT);
    test.sim.shoot("edit-5-long");
    // Left of the first letter, before the second one, and behind the end of the first
    // sentence in the second line.
    test.tap((422.0, 314.0));
    test.sim.type_text("Ja: ");
    test.sim.shoot("edit-6-start");
    test.tap((806.0, 342.0));
    test.sim.type_text("..");
    test.sim.accept();
    let expected = LONG.replace("passt.", "passt...");
    assert_eq!(test.done(), [format!("save $long Ja: {expected}")]);

    // More than fits: it follows the cursor, and a finger can move it.
    let lines: Vec<_> = (0..12).map(|i| format!("Zeile {i}")).collect();
    test.show(vec![message("$lines", &lines.join("\n"))]);
    test.tap(LAST);
    test.tap(EDIT);
    test.sim.type_text("!");
    test.wait(50);
    test.sim.shoot("edit-6-lines-end");
    let end = test.sim.area(FIELD);
    test.sim.drag((800.0, 300.0), (800.0, 390.0));
    test.wait(1000);
    test.sim.shoot("edit-6-lines-moved");
    assert!(test.sim.area(FIELD) != end);
    test.sim.type_text("?");
    test.wait(50);
    test.sim.accept();
    let expected = format!("save $lines {}!?", lines.join("\n"));
    assert_eq!(test.done(), [expected]);
}

/// The text field while a long text is edited.
const FIELD: (usize, usize, usize, usize) = (432, 284, 740, 100);

fn pictures_have_to_be_held(test: &mut Test) {
    let picture = |key: &str, id: &str| MessageRow {
        picture: ChatPicture {
            key: key.into(),
            state: PictureState::Ready,
            width: 160,
            height: 120,
            pixels: Image::from_rgb8(SharedPixelBuffer::new(160, 120)),
            hint: "".into(),
        },
        editable: false,
        ..message(id, "")
    };
    test.show(vec![picture("theirs", ""), picture("ours", "$p")]);
    let before = test.picture();
    test.tap((1160.0, 540.0));
    assert_eq!(test.done(), ["view ours"]);
    assert!(test.picture() == before);
    test.sim.press(1160.0, 540.0);
    test.wait(700);
    test.sim.release(1160.0, 540.0);
    test.wait(50);
    assert_eq!(test.done(), [""; 0]);
    test.sim.shoot("edit-7-picture");
    test.tap(DELETE);
    test.tap(EDIT);
    assert_eq!(test.done(), ["delete $p"]);
    // Holding that of somebody else is the same as touching it.
    test.sim.press(500.0, 370.0);
    test.wait(700);
    test.sim.release(500.0, 370.0);
    assert_eq!(test.done(), ["view theirs"]);
}

fn what_is_changed_stays_in_view(test: &mut Test) {
    let many = (0..40).map(|i| message(&format!("${i}"), &format!("Nachricht {i}")));
    test.show(many.collect());
    // Its frame above the keyboard, without the buttons on the right.
    let conversation = (420, 78, 840, 196);
    let framed = |test: &mut Test| test.count(ACCENT, conversation) > 300;

    // At the end, and the one that is highest on the screen.
    for y in [600.0, 130.0] {
        test.tap((1200.0, y));
        test.sim.shoot(&format!("edit-8-buttons-{y}"));
        let buttons = edit_button(test);
        test.tap(buttons);
        assert!(framed(test), "the message from {y}");
        test.sim.shoot(&format!("edit-8-typing-{y}"));
        test.tap((1234.0, 304.0));
        // The newest one is there again.
        test.sim.shoot(&format!("edit-8-end-{y}"));
    }

    // In the middle, with the lowest one just above the field.
    test.sim.drag((700.0, 200.0), (700.0, 500.0));
    test.wait(1500);
    test.sim.shoot("edit-9-middle");
    // Only its upper edge is visible.
    test.tap((1200.0, 635.0));
    test.sim.shoot("edit-9-buttons");
    let button = edit_button(test);
    assert!(button.1 < 612.0, "{button:?}");
    test.tap(button);
    assert!(framed(test));
    test.sim.shoot("edit-9-typing");
    test.tap((1234.0, 304.0));
    assert_eq!(test.done(), [""; 0]);
}

/// In the middle of "Bearbeiten", wherever it is.
fn edit_button(test: &mut Test) -> (f32, f32) {
    test.sim.draw();
    // `Theme.raised` in our bubbles is only in buttons.
    let raised = (0x23 >> 3) << 11 | (0x2a >> 2) << 5 | 0x32 >> 3;
    let column = test.sim.area((930, 76, 1, 564));
    let rows: Vec<_> = (0..column.len()).filter(|y| column[*y] == raised).collect();
    assert!(rows.len() > 45, "no whole button: {} rows", rows.len());
    (1006.0, 76.0 + rows[rows.len() / 2] as f32)
}

fn another_chat_ends_it(test: &mut Test) {
    test.show(conversation());
    test.sim.app.global::<Chat>().on_open(|_| {});
    let room = |id: &str| RoomRow {
        id: id.into(),
        name: id.into(),
        ..Default::default()
    };
    let rooms = VecModel::from(vec![room("!a"), room("!b")]);
    let chat = test.sim.app.global::<Chat>();
    chat.set_rooms(ModelRc::new(rooms));
    drop(chat);
    let before = test.picture();
    test.tap(LAST);
    test.tap(EDIT);
    test.sim.type_text(" nicht hier");
    test.tap((200.0, 76.0 + 84.0 + 42.0));
    assert!(test.picture() == before);
    test.tap(COMPOSER);
    test.sim.type_text("Hallo");
    test.sim.accept();
    assert_eq!(test.done(), ["send Hallo"]);
}
