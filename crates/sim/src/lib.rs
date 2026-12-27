//! The screens on the PC, with the renderer and the embedded fonts of the board.

pub mod host;

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use p4m_ui::slint::platform::software_renderer::{
    MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel,
};
use p4m_ui::slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use p4m_ui::slint::{ComponentHandle, LogicalPosition, PhysicalSize, PlatformError, SharedString};
use p4m_ui::{App, KeyboardInput};

pub const W: usize = 1280;
pub const H: usize = 720;

struct Pc {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for Pc {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
}

/// The app without a glass: takes touches and returns pictures.
pub struct Sim {
    pub app: App,
    window: Rc<MinimalSoftwareWindow>,
    pixels: Vec<Rgb565Pixel>,
    dir: PathBuf,
    /// Width and height of what each picture changed, until somebody empties it.
    pub drawn: Vec<(u32, u32)>,
}

impl Sim {
    /// Pictures go to `dir`. Works once per process, because Slint does.
    pub fn new(dir: &Path) -> Self {
        fs::create_dir_all(dir).expect("create the directory");
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.set_size(PhysicalSize::new(W as u32, H as u32));
        p4m_ui::slint::platform::set_platform(Box::new(Pc {
            window: window.clone(),
            start: Instant::now(),
        }))
        .expect("set the platform");
        Self {
            app: start_app(&window),
            window,
            pixels: vec![Rgb565Pixel(0); W * H],
            dir: dir.into(),
            drawn: Vec::new(),
        }
    }

    /// Start the app again, as after switching the device off and on.
    pub fn restart(&mut self) {
        self.app.hide().expect("hide the UI");
        self.app = start_app(&self.window);
    }

    /// Run timers and draw, as the main loop of the firmware does.
    pub fn update(&mut self) {
        p4m_ui::slint::platform::update_timers_and_animations();
        self.window.draw_if_needed(|renderer| {
            let region = renderer.render(&mut self.pixels, W);
            let size = region.bounding_box_size();
            self.drawn.push((size.width, size.height));
        });
    }

    /// Draw everything, not only what is different.
    pub fn draw(&mut self) {
        // Reactions to a changed layout come with the next picture.
        self.update();
        self.window.request_redraw();
        self.update();
    }

    /// The pixels in a part of the picture: x, y, width and height.
    pub fn area(&self, (x, y, width, height): (usize, usize, usize, usize)) -> Vec<u16> {
        let lines = self.pixels.chunks(W).skip(y).take(height);
        lines.flat_map(|l| &l[x..x + width]).map(|p| p.0).collect()
    }

    pub fn shoot(&mut self, name: &str) {
        self.draw();
        let rgb: Vec<u8> = self
            .pixels
            .iter()
            .flat_map(|p| {
                let (r, g, b) = (p.0 >> 11, (p.0 >> 5) & 63, p.0 & 31);
                [
                    (r * 255 / 31) as u8,
                    (g * 255 / 63) as u8,
                    (b * 255 / 31) as u8,
                ]
            })
            .collect();
        let path = self.dir.join(format!("{name}.png"));
        write_png(&path, &rgb);
        println!("{}", path.display());
    }

    pub fn tap(&mut self, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
            WindowEvent::PointerExited,
        ] {
            self.window.dispatch_event(event);
        }
        self.update();
    }

    /// Put the finger down and leave it there.
    pub fn press(&mut self, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        self.window
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        self.update();
    }

    pub fn release(&mut self, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        self.window
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        self.window.dispatch_event(WindowEvent::PointerExited);
        self.update();
    }

    /// Put the finger down, move it in steps and lift it.
    pub fn drag(&mut self, from: (f32, f32), to: (f32, f32)) {
        let button = PointerEventButton::Left;
        let at = |i: f32| {
            let along = |a: f32, b: f32| a + (b - a) * i / 10.0;
            LogicalPosition::new(along(from.0, to.0), along(from.1, to.1))
        };
        let position = at(0.0);
        self.window
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        for i in 1..=10 {
            let position = at(i as f32);
            self.window
                .dispatch_event(WindowEvent::PointerMoved { position });
            self.update();
        }
        let position = at(10.0);
        self.window
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        self.window.dispatch_event(WindowEvent::PointerExited);
        self.update();
    }

    pub fn type_text(&self, text: &str) {
        for c in text.chars() {
            press(&self.window, c.into());
        }
    }

    pub fn accept(&self) {
        press(&self.window, Key::Return.into());
    }
}

fn start_app(window: &Rc<MinimalSoftwareWindow>) -> App {
    let app = App::new().expect("create the UI");
    app.show().expect("show the UI");

    // As in the firmware: the on-screen keys become key events.
    let keys = app.global::<KeyboardInput>();
    let to = window.clone();
    keys.on_key(move |text| press(&to, text));
    let to = window.clone();
    keys.on_backspace(move || press(&to, Key::Backspace.into()));
    let to = window.clone();
    keys.on_accept(move || press(&to, Key::Return.into()));
    drop(keys);
    app
}

fn press(window: &MinimalSoftwareWindow, text: SharedString) {
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

fn write_png(path: &Path, rgb: &[u8]) {
    let file = BufWriter::new(File::create(path).expect("create the PNG"));
    let mut encoder = png::Encoder::new(file, W as u32, H as u32);
    encoder.set_color(png::ColorType::Rgb);
    let mut writer = encoder.write_header().expect("PNG header");
    writer.write_image_data(rgb).expect("PNG data");
}
