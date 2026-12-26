//! The page that reads the login of a WiFi from a QR code, and the camera for it.

use std::cell::RefCell;
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys::*;
use log::{error, info, warn};
use p4m_core::channel::{Sender, channel};
use p4m_core::qr::Reader;
use p4m_core::wifi_code::{self, Code};
use p4m_ui::slint::ComponentHandle;
use p4m_ui::{App, Call, CallStep, Nav, Page, Wifi as WifiPage, WifiStep};

use crate::Event;
use crate::board::camera::{Frame, Mode};
use crate::board::ppa::Picture;
use crate::board::video::{Preview, Video};
use crate::tasks::{NORMAL, Task};

/// The squares of a code are small.
const MODE: Mode = Mode::Large;
/// Where the preview is: `CodePlace` in crates/ui/ui/wifi.slint. In sixteenths of
/// 720x1280.
const PLACE: (usize, usize) = (140, 116);
const SIZE: usize = 7;
/// Enough to aim, and all others are for the reader.
const RATE: u32 = 15;
/// The camera does not stay on when nobody is there any more.
const LONGEST: Duration = Duration::from_secs(120);
/// Reading a picture. The code in it is unpacked on the stack.
pub const READER: Task = Task {
    name: "codes",
    stack: 128 * 1024,
    priority: NORMAL,
    core: Some(Core::Core1),
};

/// Pictures of the camera (6 MB), the reader and what it works on (4 MB). With less than this
/// free, the next task that wants memory would restart the board.
const MEMORY: usize = 11 << 20;
/// The reader needs a piece like this. Without it the program would end.
const LARGEST: usize = 3 << 20;

/// One at a time, because each needs so much memory. The last one can still be at work.
static LAST: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

/// When the camera did not start, the reason can be over in a moment. It takes longer
/// with each time.
const AGAIN: Duration = Duration::from_millis(500);

pub struct CodePage {
    camera: RefCell<Camera>,
    events: Sender<Event>,
}

enum Camera {
    Off,
    On(Scanner),
    Failed { tries: u32, at: Instant },
}

impl CodePage {
    pub fn new(app: &App, events: Sender<Event>) -> Self {
        let weak = app.as_weak();
        // The camera follows in `keep_camera`.
        app.global::<WifiPage>().on_scan_code(move || {
            let Some(app) = weak.upgrade() else { return };
            let page = app.global::<WifiPage>();
            page.set_code_hint("".into());
            page.set_step(WifiStep::Code);
        });
        Self {
            camera: RefCell::new(Camera::Off),
            events,
        }
    }

    /// To be called all the time: the camera is on while this page is on the screen, and
    /// at no other time. Returns whether it is on.
    pub fn keep_camera(&self, app: &App) -> bool {
        let page = app.global::<WifiPage>();
        let is_open = page.get_step() == WifiStep::Code
            && app.global::<Nav>().get_page() == Page::Wifi
            && !app.global::<Call>().get_open();
        let mut camera = self.camera.borrow_mut();
        let tries = match &*camera {
            Camera::On(scanner) if is_open && !scanner.is_too_long() => return true,
            Camera::Failed { tries, at } if is_open && at.elapsed() < AGAIN * *tries => {
                return false;
            }
            Camera::Failed { tries, .. } if is_open => *tries,
            Camera::Off if is_open => 0,
            _ => {
                *camera = Camera::Off;
                if page.get_step() == WifiStep::Code {
                    page.set_step(WifiStep::List);
                }
                return false;
            }
        };
        let (next, hint) = match self.start(app, tries) {
            Ok(scanner) => (Camera::On(scanner), ""),
            Err(hint) => {
                let (tries, at) = (tries + 1, Instant::now());
                (Camera::Failed { tries, at }, hint)
            }
        };
        page.set_code_hint(hint.into());
        *camera = next;
        matches!(*camera, Camera::On(_))
    }

    /// Or what to tell the user.
    fn start(&self, app: &App, tries: u32) -> Result<Scanner, &'static str> {
        if app.global::<Call>().get_step() != CallStep::None {
            return Err("Die Kamera wird für ein Gespräch gebraucht.");
        }
        Scanner::start(self.events.clone()).map_err(|e| match e.code() {
            // Right after the last time the memory is still in pieces.
            ESP_ERR_NO_MEM if tries < 2 => "",
            // The last reader is not done yet.
            ESP_ERR_INVALID_STATE if tries < 4 => "",
            ESP_ERR_NO_MEM => "Dafür ist gerade zu wenig Speicher frei.",
            // It is in the log.
            _ => "Die Kamera geht gerade nicht.",
        })
    }

    /// The text of a code that the camera saw.
    pub fn read(&self, app: &App, text: &str) {
        // It can still be from a picture before the page was left.
        if !matches!(*self.camera.borrow(), Camera::On(_)) {
            return;
        }
        let page = app.global::<WifiPage>();
        match wifi_code::parse(text) {
            Code::Login { ssid, password } => {
                *self.camera.borrow_mut() = Camera::Off;
                page.invoke_join(ssid.into(), password.into());
            }
            Code::Enterprise => page.set_code_hint(
                "Dieses WLAN verlangt einen Benutzernamen. Das geht hier nicht.".into(),
            ),
            Code::Other => page.set_code_hint("In diesem Code steht kein WLAN.".into()),
        }
    }
}

/// The brightness from the camera's lines, which are "U Y Y" and "V Y Y" in turns.
pub fn copy_grey(frame: &Frame, grey: &mut Vec<u8>) {
    frame.pixels().forget_cached();
    grey.clear();
    for three in frame.pixels()[..frame.mode().bytes()].chunks_exact(3) {
        grey.extend_from_slice(&three[1..]);
    }
}

/// The camera is on until this is dropped.
struct Scanner {
    _video: Video,
    since: Instant,
}

impl Scanner {
    /// What it reads comes as [`Event::Code`]. That can be a login, so it is not logged.
    fn start(events: Sender<Event>) -> Result<Self, EspError> {
        let mut last = LAST.lock().unwrap();
        // It ends after the picture that it is at. The screens do not wait for that.
        if last.as_ref().is_some_and(|reader| !reader.is_finished()) {
            return Err(EspError::from_infallible::<ESP_ERR_INVALID_STATE>());
        }
        if last.take().is_some_and(|reader| reader.join().is_err()) {
            error!("the reader of codes failed");
        }
        let free = unsafe { heap_caps_get_free_size(MALLOC_CAP_SPIRAM) };
        let largest = unsafe { heap_caps_get_largest_free_block(MALLOC_CAP_SPIRAM) };
        if free < MEMORY || largest < LARGEST {
            let (free, largest) = (free / 1024, largest / 1024);
            warn!("too little memory to read codes: {free} KB, {largest} KB in one piece");
            return Err(EspError::from_infallible::<ESP_ERR_NO_MEM>());
        }
        // All large buffers are there from the start and go round.
        let (width, height) = (MODE.width(), MODE.height());
        let mut reader = Reader::new(width, height);
        let (to_reader, pictures) = channel::<Vec<u8>>();
        let (back, empty) = channel();
        let _ = back.send(Vec::with_capacity(width * height));

        let screen = events.clone();
        let preview = Preview {
            size: SIZE,
            position: PLACE,
            // A phone is much brighter than a room in the evening.
            spot: true,
            show: Box::new(move |picture: Picture| {
                if let Ok(mut grey) = empty.try_recv() {
                    copy_grey(&picture.frame, &mut grey);
                    let _ = to_reader.send(grey);
                }
                let _ = screen.send(Event::Preview(Some(picture)));
            }),
        };
        let video = Video::start(Some(preview), None, RATE, Some(MODE))?;
        let work = move || {
            while let Ok(grey) = pictures.recv() {
                let texts = reader.read(&grey);
                #[cfg(feature = "remote")]
                {
                    let ((marks, codes), read) = (reader.seen(), texts.len());
                    info!("codes: {marks} corner marks, {codes} codes, {read} of them read");
                }
                for text in texts {
                    let _ = events.send(Event::Code(text));
                }
                let _ = back.send(grey);
            }
        };
        *last = Some(READER.spawn(work).expect("start the reader of codes"));
        info!("camera: on to read a code");
        Ok(Self {
            _video: video,
            since: Instant::now(),
        })
    }

    fn is_too_long(&self) -> bool {
        self.since.elapsed() > LONGEST
    }
}

impl Drop for Scanner {
    fn drop(&mut self) {
        info!("camera: no longer needed for a code");
    }
}
