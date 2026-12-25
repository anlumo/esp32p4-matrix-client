//! The pictures in the conversation, and the large one over everything. Belongs to the
//! task that draws.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use p4m_client::media::PictureError;
use p4m_client::room::{Body, Image, Message};
use p4m_core::picture::fit;
use p4m_ui::slint::{ComponentHandle, Image as Pixels, SharedString, Weak};
use p4m_ui::{App, ChatPicture, PictureState, Viewer};
use ruma::RoomId;

use crate::matrix::Matrix;
use crate::pictures::{Picture, SMALL};

/// Bytes of small pictures to keep, about 20 of them. The others are loaded again when
/// they come into view.
const KEEP: usize = 3 << 20;

pub struct PictureUi {
    app: Weak<App>,
    matrix: Matrix,
    small: RefCell<HashMap<String, Entry>>,
    /// Counts up, to know what was used last.
    clock: Cell<u64>,
    /// What the large view shows.
    open: RefCell<String>,
}

struct Entry {
    used: u64,
    state: State,
}

enum State {
    Loading,
    Ready(Pixels),
    Failed(Arc<PictureError>),
}

impl State {
    fn bytes(&self) -> usize {
        match self {
            Self::Ready(pixels) => {
                let size = pixels.size();
                2 * size.width as usize * size.height as usize
            }
            _ => 0,
        }
    }
}

/// The message can be edited, and two can have the same file.
fn key(message: &Message, image: &Image) -> String {
    format!("{} {}", message.id, image.file.url)
}

fn can_work_later(error: &PictureError) -> bool {
    matches!(error, PictureError::Request(_))
}

fn hint(error: &PictureError) -> &'static str {
    match error {
        PictureError::TooLarge => "Das Bild ist zu groß für dieses Gerät",
        PictureError::Format => "Dieses Bildformat kann das Gerät nicht anzeigen",
        PictureError::Broken => "Das Bild ist beschädigt",
        PictureError::Request(_) => "Das Bild wurde nicht geladen",
    }
}

impl PictureUi {
    pub fn new(app: &App, matrix: Matrix) -> Rc<Self> {
        let ui = Rc::new(Self {
            app: app.as_weak(),
            matrix,
            small: Default::default(),
            clock: Default::default(),
            open: Default::default(),
        });
        let to = ui.clone();
        app.global::<Viewer>().on_close(move || to.close());
        ui
    }

    /// The picture of a message for its row.
    pub fn row(&self, message: &Message) -> ChatPicture {
        let Body::Image(image) = &message.body else {
            return ChatPicture::default();
        };
        let key = key(message, image);
        // Keeps the place until it is loaded. If the sender lied, it changes then.
        let (width, height) = fit(image.size.unwrap_or(SMALL), SMALL);
        let mut row = ChatPicture {
            key: SharedString::from(&key),
            width: width as i32,
            height: height as i32,
            ..Default::default()
        };
        match self.small.borrow().get(&key).map(|entry| &entry.state) {
            None => row.state = PictureState::Waiting,
            Some(State::Loading) => row.state = PictureState::Loading,
            Some(State::Ready(pixels)) => {
                row.state = PictureState::Ready;
                let size = pixels.size();
                (row.width, row.height) = (size.width as i32, size.height as i32);
                row.pixels = pixels.clone();
            }
            Some(State::Failed(e)) => {
                row.state = PictureState::Failed;
                row.hint = hint(e).into();
                if can_work_later(e) {
                    row.hint.push_str(". Antippen für neuen Versuch");
                }
            }
        }
        row
    }

    fn find(&self, room: &RoomId, wanted: &str) -> Option<Image> {
        let find = |room: &p4m_client::room::Room| {
            room.messages()
                .iter()
                .find_map(|message| match &message.body {
                    Body::Image(image) if key(message, image) == wanted => Some((**image).clone()),
                    _ => None,
                })
        };
        self.matrix.client()?.with_room(room, find)?
    }

    fn keep(&self, key: &str, state: State) {
        let used = self.clock.get() + 1;
        self.clock.set(used);
        let mut small = self.small.borrow_mut();
        small.insert(key.into(), Entry { used, state });
        while small.values().map(|e| e.state.bytes()).sum::<usize>() > KEEP {
            let ready = small.iter().filter(|(_, e)| e.state.bytes() > 0);
            let oldest = ready
                .min_by_key(|(_, e)| e.used)
                .map(|(key, _)| key.clone());
            small.remove(&oldest.unwrap());
        }
    }

    /// A picture that is not loaded came into view.
    pub fn seen(&self, room: &RoomId, key: &str) {
        if self.small.borrow().contains_key(key) {
            return;
        }
        if let Some(image) = self.find(room, key) {
            self.keep(key, State::Loading);
            self.matrix.load_picture(key.into(), image, false);
        }
    }

    /// The user touched a picture: show it large, or try again.
    pub fn open(&self, room: &RoomId, key: &str) {
        let failed = match self.small.borrow().get(key).map(|e| &e.state) {
            Some(State::Failed(e)) => Some(can_work_later(e)),
            _ => None,
        };
        match failed {
            Some(true) => {
                self.small.borrow_mut().remove(key);
                return self.seen(room, key);
            }
            // The large one is the same file.
            Some(false) => return,
            None => {}
        }
        let (Some(image), Some(app)) = (self.find(room, key), self.app.upgrade()) else {
            return;
        };
        *self.open.borrow_mut() = key.into();
        let viewer = app.global::<Viewer>();
        viewer.set_pixels(Pixels::default());
        viewer.set_hint("".into());
        viewer.set_state(PictureState::Loading);
        viewer.set_shown(true);
        self.matrix.load_picture(key.into(), image, true);
    }

    pub fn loaded(&self, key: &str, large: bool, picture: Result<Picture, Arc<PictureError>>) {
        let state = match picture {
            Ok(picture) => State::Ready(Pixels::from_rgb565(picture.0)),
            Err(e) => State::Failed(e),
        };
        if !large {
            // Not if the user has logged out or opened another room.
            if self.small.borrow().contains_key(key) {
                self.keep(key, state);
            }
        } else if *self.open.borrow() == key
            && let Some(app) = self.app.upgrade()
        {
            let viewer = app.global::<Viewer>();
            match state {
                State::Ready(pixels) => {
                    viewer.set_pixels(pixels);
                    viewer.set_state(PictureState::Ready);
                }
                State::Failed(e) => {
                    viewer.set_hint(hint(&e).into());
                    viewer.set_state(PictureState::Failed);
                }
                State::Loading => {}
            }
        }
    }

    /// Close the large view and free its memory.
    fn close(&self) {
        self.open.borrow_mut().clear();
        if let Some(app) = self.app.upgrade() {
            let viewer = app.global::<Viewer>();
            viewer.set_shown(false);
            viewer.set_pixels(Pixels::default());
        }
    }

    /// Another room is opened.
    pub fn leave_room(&self) {
        self.close();
        self.matrix.forget_pictures();
        let mut small = self.small.borrow_mut();
        // They are asked for again when they are in view.
        small.retain(|_, e| matches!(e.state, State::Ready(_)));
    }

    /// The user has logged out.
    pub fn clear(&self) {
        self.leave_room();
        self.small.borrow_mut().clear();
    }
}
