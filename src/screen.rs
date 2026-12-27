//! Slint on the board: window, drawing into the framebuffers, input.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use esp_idf_svc::sys::{uxTaskPriorityGet, vTaskPrioritySet};
use log::info;
use p4m_ui::slint::platform::software_renderer::{
    MinimalSoftwareWindow, RenderingRotation, RepaintBufferType, Rgb565Pixel,
};
use p4m_ui::slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    duration_until_next_timer_update, set_platform, update_timers_and_animations,
};
use p4m_ui::slint::{ComponentHandle, LogicalPosition, PhysicalSize, PlatformError};
use p4m_ui::{App, KeyboardInput};

use crate::board::display::{Display, PANEL_H, PANEL_W};
use crate::board::player;
use crate::board::ppa::{Picture, Ppa, Shared};

struct Board {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for Board {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
}

/// Holding a finger still for this long opens the WiFi setup.
const LONG_PRESS: Duration = Duration::from_secs(3);
/// How far a "still" finger may wander, in pixels.
const LONG_PRESS_RANGE: f32 = 24.0;
/// While the video of somebody else moves at least this often, the preview is drawn along
/// with it. On its own it would have the large picture scaled again each time.
const VIDEO_MOVES: Duration = Duration::from_millis(100);

const SHORTEST_REST: Duration = Duration::from_millis(200);

/// New pictures of somebody else that got onto the glass, for tests.
pub static VIDEO_PICTURES: AtomicU32 = AtomicU32::new(0);

/// Drawing times, logged every few seconds while something moves.
struct Stats {
    since: Instant,
    frames: u32,
    drawing: Duration,
    slowest: Duration,
    /// How often Slint drew something, how long that took, and the size of the last part.
    slint: (u32, Duration, (u32, u32)),
}

impl Stats {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            frames: 0,
            drawing: Duration::ZERO,
            slowest: Duration::ZERO,
            slint: Default::default(),
        }
    }
}

pub struct Screen {
    pub app: App,
    pub display: Display,
    window: Rc<MinimalSoftwareWindow>,
    pointer: Cell<Option<LogicalPosition>>,
    /// A short tap can be over before anybody asks.
    touched: Cell<bool>,
    /// Where and when a finger came down that has not moved since.
    resting: Cell<Option<(LogicalPosition, Instant)>>,
    /// Lies on top of what Slint draws.
    preview: Option<Picture>,
    /// The same with the video of somebody else, below the preview.
    shared: Option<Arc<Shared>>,
    shared_since: Instant,
    shared_is_new: bool,
    ppa: Option<Ppa>,
    /// There is a new picture of one of them.
    moved: bool,
    /// One of them is in a buffer.
    painted: bool,
    /// What Slint changed last is only in one of the two buffers.
    behind: bool,
    /// One of them is gone. Slint does not know what was below it.
    uncovered: bool,
    stats: Stats,
}

impl Screen {
    pub fn new(display: Display) -> Self {
        // Two buffers take turns, so each also needs what changed one picture ago.
        let window = MinimalSoftwareWindow::new(RepaintBufferType::SwappedBuffers);
        window.set_size(PhysicalSize::new(PANEL_H as u32, PANEL_W as u32));
        set_platform(Box::new(Board {
            window: window.clone(),
            start: Instant::now(),
        }))
        .expect("Slint starts once");
        let app = App::new().expect("create the screens");
        app.show().expect("show the window");

        let keyboard = app.global::<KeyboardInput>();
        let to = window.clone();
        keyboard.on_key(move |text| type_key(&to, text));
        let to = window.clone();
        keyboard.on_backspace(move || type_key(&to, Key::Backspace.into()));
        let to = window.clone();
        keyboard.on_accept(move || type_key(&to, Key::Return.into()));

        Self {
            app,
            display,
            window,
            pointer: Cell::new(None),
            touched: Cell::new(false),
            resting: Cell::new(None),
            preview: None,
            shared: None,
            shared_since: Instant::now(),
            shared_is_new: false,
            ppa: None,
            moved: false,
            painted: false,
            behind: true,
            uncovered: false,
            stats: Stats::new(),
        }
    }

    /// A finger at a point of the picture, or none.
    pub fn touch(&self, point: Option<(u16, u16)>) {
        let button = PointerEventButton::Left;
        if point.is_some() {
            self.touched.set(true);
        }
        match (point, self.pointer.get()) {
            (Some((x, y)), before) => {
                let position = LogicalPosition::new(x.into(), y.into());
                self.pointer.set(Some(position));
                self.resting.set(match self.resting.get() {
                    _ if before.is_none() => Some((position, Instant::now())),
                    Some((start, _))
                        if (start.x - position.x)
                            .abs()
                            .max((start.y - position.y).abs())
                            > LONG_PRESS_RANGE =>
                    {
                        None
                    }
                    same => same,
                });
                self.window.dispatch_event(if before.is_some() {
                    WindowEvent::PointerMoved { position }
                } else {
                    WindowEvent::PointerPressed { position, button }
                });
            }
            (None, Some(position)) => {
                self.pointer.set(None);
                self.resting.set(None);
                self.window
                    .dispatch_event(WindowEvent::PointerReleased { position, button });
                self.window.dispatch_event(WindowEvent::PointerExited);
            }
            (None, None) => {}
        }
    }

    /// The next picture of the camera, or none any more.
    pub fn set_preview(&mut self, picture: Option<Picture>) {
        self.need_ppa(picture.is_some());
        self.uncovered |= picture.is_none() && self.preview.is_some() && self.painted;
        let along = self.shared.is_some() && self.shared_since.elapsed() < VIDEO_MOVES;
        self.moved |= !along;
        if self.uncovered {
            self.window.request_redraw();
        }
        self.preview = picture;
    }

    /// The next picture of somebody else, or none any more.
    pub fn set_shared(&mut self, picture: Option<Arc<Shared>>) {
        let area = |picture: &Option<Arc<Shared>>| picture.as_ref().map(|p| p.covers);
        self.uncovered |=
            self.shared.is_some() && self.painted && area(&self.shared) != area(&picture);
        self.need_ppa(picture.is_some());
        self.shared_is_new = picture.is_some();
        self.shared = picture;
        self.shared_since = Instant::now();
        self.moved = true;
        if self.uncovered {
            self.window.request_redraw();
        }
    }

    /// They keep coming while the call is small, 15 times per second. Those that never got
    /// onto the glass cover nothing, so nothing has to be drawn when they go.
    pub fn hide_videos(&mut self) {
        if !self.painted && (self.preview.is_some() || self.shared.is_some()) {
            (self.preview, self.shared) = (None, None);
            (self.moved, self.shared_is_new) = (false, false);
        }
        if self.preview.is_some() {
            self.set_preview(None);
        }
        if self.shared.is_some() {
            self.set_shared(None);
        }
    }

    fn need_ppa(&mut self, needed: bool) {
        if needed && self.ppa.is_none() {
            // An error is in the log.
            self.ppa = Ppa::new().ok();
        }
    }

    /// Since the last call, or now.
    pub fn is_touched(&self) -> bool {
        self.touched.take() || self.pointer.get().is_some()
    }

    /// True once per long press.
    pub fn long_press(&self) -> bool {
        let done = matches!(self.resting.get(), Some((_, since)) if since.elapsed() >= LONG_PRESS);
        if done {
            self.resting.set(None);
        }
        done
    }

    /// Draw everything into new framebuffers, after a sleep.
    pub fn redraw(&mut self) {
        self.uncovered = true;
        self.window.request_redraw();
        self.update();
    }

    /// Instead of [`Self::update`] while the display is dark: only the timers run on.
    pub fn rest(&self) -> Duration {
        update_timers_and_animations();
        // Nobody sees what is animated.
        let next = duration_until_next_timer_update().unwrap_or(Duration::MAX);
        next.max(SHORTEST_REST)
    }

    /// Bring the glass up to date. Returns how long the loop may sleep.
    pub fn update(&mut self) -> Duration {
        update_timers_and_animations();
        // Before the decoder on the same core, or drawing would wait for it several times
        // for each picture. It is mostly the PPA that works.
        let priority = self.shared.is_some().then(|| unsafe {
            let before = uxTaskPriorityGet(core::ptr::null_mut());
            vTaskPrioritySet(core::ptr::null_mut(), u32::from(player::PRIORITY) + 1);
            before
        });
        // Slint looks at everything on the screen before it knows that nothing has changed.
        // That takes longer than to draw a video, so it is only asked if it wants to.
        let mut drawing = Duration::ZERO;
        let mut drawn = self.render(&mut drawing);
        let moved = core::mem::take(&mut self.moved);
        if drawn {
            self.behind = true;
        } else if moved && self.behind {
            self.window.request_redraw();
            drawn = self.render(&mut drawing);
            self.behind = false;
        } else if moved {
            drawn = self.show_videos(&mut drawing);
        }
        if let Some(before) = priority {
            unsafe { vTaskPrioritySet(core::ptr::null_mut(), before) };
        }
        if drawn {
            self.count(drawing);
            if core::mem::take(&mut self.shared_is_new) {
                VIDEO_PICTURES.fetch_add(1, Ordering::Relaxed);
            }
        }
        if self.window.has_active_animations() {
            return Duration::from_millis(1);
        }
        let next = duration_until_next_timer_update().unwrap_or(Duration::from_secs(1));
        if self.resting.get().is_some() {
            next.min(Duration::from_millis(100))
        } else {
            next
        }
    }

    /// Only the videos: all below them is the same in both buffers.
    fn show_videos(&mut self, drawing: &mut Duration) -> bool {
        let (shared, preview) = (self.shared.as_deref(), self.preview.as_ref());
        let Some(ppa) = &self.ppa else { return false };
        if shared.is_none() && preview.is_none() {
            return false;
        }
        let start = Instant::now();
        self.display.paint(ppa, shared, preview, &(0..0));
        *drawing = start.elapsed();
        self.display.show(0..1);
        self.painted = true;
        true
    }

    /// What Slint wants to change, and the videos on top. Returns whether it was anything.
    fn render(&mut self, drawing: &mut Duration) -> bool {
        let (display, slint) = (&mut self.display, &mut self.stats.slint);
        let (shared, preview) = (self.shared.as_deref(), self.preview.as_ref());
        let videos = shared.is_some() || preview.is_some();
        let ppa = self.ppa.as_ref().filter(|_| videos);
        let uncovered = core::mem::take(&mut self.uncovered);
        let drawn = self.window.clone().draw_if_needed(|renderer| {
            // Has to match `to_picture` in board/touch.rs (tested with
            // `cargo test -p p4m-sim`).
            renderer.set_rendering_rotation(RenderingRotation::Rotate270);
            if uncovered {
                // Every change forgets what is in the buffers, so all is drawn again.
                renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                renderer.set_repaint_buffer_type(RepaintBufferType::SwappedBuffers);
            }
            let buffer = display.back_buffer();
            let start = Instant::now();
            // SAFETY: `Rgb565Pixel` is a transparent u16.
            let pixels = unsafe {
                core::slice::from_raw_parts_mut(
                    buffer.as_mut_ptr().cast::<Rgb565Pixel>(),
                    buffer.len(),
                )
            };
            let region = renderer.render(pixels, PANEL_W);
            let (top, size) = (region.bounding_box_origin(), region.bounding_box_size());
            slint.0 += 1;
            slint.1 += start.elapsed();
            slint.2 = (size.width, size.height);
            let mut lines = top.y as usize..(top.y as usize + size.height as usize).min(PANEL_H);
            // Always, because the other buffer has older pictures there.
            if let Some(ppa) = ppa {
                display.paint(ppa, shared, preview, &lines);
                // Nothing for the cache, but the buffers have to be swapped.
                lines = 0..1;
            }
            *drawing = start.elapsed();
            if !lines.is_empty() {
                display.show(lines);
            }
        });
        if drawn {
            self.painted = videos;
        }
        drawn
    }

    fn count(&mut self, drawing: Duration) {
        let stats = &mut self.stats;
        stats.frames += 1;
        stats.drawing += drawing;
        stats.slowest = stats.slowest.max(drawing);
        let period = stats.since.elapsed();
        if period > Duration::from_secs(5) {
            let (times, slint, part) = stats.slint;
            info!(
                "drew {} pictures in {:.1} s, {:.1} ms on average, {:.1} ms at most; \
                 Slint {times} times, {:.1} ms on average, the last part {part:?}",
                stats.frames,
                period.as_secs_f32(),
                stats.drawing.as_secs_f32() * 1000.0 / stats.frames as f32,
                stats.slowest.as_secs_f32() * 1000.0,
                slint.as_secs_f32() * 1000.0 / times.max(1) as f32
            );
            *stats = Stats::new();
        }
    }
}

fn type_key(window: &MinimalSoftwareWindow, text: p4m_ui::slint::SharedString) {
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}
