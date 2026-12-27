//! Matrix client for the Waveshare ESP32-P4-WIFI6-Touch-LCD-7.
//!
//! The main task owns the screens. Everything else runs in its own task and
//! reports with an [`Event`].

mod battery;
mod board;
mod calls;
mod clock;
mod codes;
mod http;
mod matrix;
mod menu;
mod nap;
mod net;
mod portal;
#[cfg(feature = "remote")]
mod remote;
mod screen;
mod settings;
mod setup;
mod sleep;
mod tasks;
mod videos;
mod wifi;

use std::sync::Arc;
use std::time::{Duration, Instant};

use esp_idf_svc::sys::*;
use log::{error, info};
use p4m_app::matrix::Update;
use p4m_core::channel::{Receiver, RecvTimeoutError, channel};
use p4m_ui::slint::ComponentHandle;
use p4m_ui::{App, Backlight, Call, KeyboardInput, Nav};

use battery::Meter;
use board::audio;
use board::display::{Display, set_backlight};
use board::ppa::{Picture, Shared};
use screen::Screen;
use settings::Settings;
use setup::Setup;
use sleep::Sleeper;
use wifi::WifiEvent;

/// The main loop has to feed the watchdog now and then, even when nothing happens.
const LONGEST_PAUSE: Duration = Duration::from_secs(2);
const LOG_MEMORY: Duration = Duration::from_secs(60);

mod app_desc {
    #![allow(unexpected_cfgs)]
    esp_idf_svc::sys::esp_app_desc!();
}

pub enum Event {
    /// The finger, as a point of the picture; `None` when it was lifted.
    Touch(Option<(u16, u16)>),
    /// A short press of the button for the sleep.
    Button,
    Wifi(WifiEvent),
    Matrix(Update),
    /// The pixels on the glass, for a screenshot.
    #[cfg(feature = "remote")]
    Shot(p4m_core::channel::Sender<Vec<u8>>),
    /// What the camera sees, to lie on top of the screen.
    Preview(Option<Picture>),
    /// The video of somebody else, to lie on top of the screen.
    Shared(Option<Arc<Shared>>),
    /// The text of a QR code in front of the camera.
    Code(String),
}

fn main() {
    link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    info!("=== Matrix client {} ===", env!("CARGO_PKG_VERSION"));
    clock::start_at_build_time();
    p4m_livekit::aes::use_hardware(board::gcm::hardware);

    let settings = Settings::open().expect("open the settings");
    let brightness = settings.brightness();
    let mut screen = Screen::new(Display::new().expect("set up the display"));
    screen.update();
    set_backlight(brightness);
    info!("first picture is on the glass, brightness {brightness} %");
    menu::connect(&screen.app);

    let (events, inbox) = channel();
    info!("I2C devices: {:02X?}", board::scan_i2c());
    board::ov5647::switch_off();
    if let Err(e) = audio::start(settings.speaker(), settings.microphone()) {
        error!("no audio: {e}");
    }
    if let Err(e) = board::touch::start(events.clone()) {
        error!("no touch: {e}");
    }
    sleep::start_button(events.clone());
    // While the chip naps, the backlight stays off and the ESP32-C6 on.
    unsafe { esp_sleep_enable_gpio_switch(false) };
    #[cfg(feature = "remote")]
    remote::start_console(events.clone());
    let matrix = matrix::start(device_name(), events.clone()).expect("open the storage");
    let wifi = wifi::start(settings, device_name(), events.clone());
    let setup = Setup::new(&screen.app, &wifi, matrix, events);
    run(screen, &setup, Sleeper::new(wifi), &inbox)
}

fn run(mut screen: Screen, setup: &Setup, mut sleeper: Sleeper, inbox: &Receiver<Event>) -> ! {
    log_memory();
    let mut memory_logged = Instant::now();
    let mut pause = Duration::ZERO;
    let mut meter = Meter::new();
    // The main loop feeds the watchdog; a stuck one restarts the board.
    unsafe { esp_task_wdt_add(core::ptr::null_mut()) };
    loop {
        unsafe { esp_task_wdt_reset() };
        let event = inbox.recv_timeout(pause.min(LONGEST_PAUSE));
        let since = Instant::now();
        match event {
            Ok(event) => handle(event, &mut screen, setup),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => unreachable!("`setup` holds a sender"),
        }
        while let Ok(event) = inbox.try_recv() {
            handle(event, &mut screen, setup);
        }
        setup.ui.idle(setup.keeps_awake(&screen), Instant::now());
        let asleep = sleeper.follow(&mut screen, setup, since);
        if screen.long_press() && !is_held(&screen.app) {
            info!("long press: WiFi setup");
            screen.app.global::<Nav>().invoke_show_wifi();
        }
        let scans = setup.codes.keep_camera(&screen.app);
        if !scans && !shows_videos(&screen.app) {
            // The next one can still be on its way when the user looks at the chats.
            screen.hide_videos();
        }
        meter.follow(&screen.app, asleep);
        pause = match asleep {
            true => sleeper.rest(&screen),
            false => screen.update(),
        };
        if memory_logged.elapsed() > LOG_MEMORY {
            memory_logged = Instant::now();
            log_memory();
        }
    }
}

fn handle(event: Event, screen: &mut Screen, setup: &Setup) {
    match event {
        Event::Button => setup.ui.press_button(),
        Event::Touch(point) => {
            if setup.ui.touch(point.is_some()) {
                screen.touch(point);
            }
        }
        Event::Wifi(event) => setup.show(&screen.app, event),
        Event::Matrix(update) => setup.ui.update(update),
        Event::Preview(picture) => screen.set_preview(picture),
        Event::Shared(picture) => screen.set_shared(picture),
        Event::Code(text) => setup.codes.read(&screen.app, &text),
        #[cfg(feature = "remote")]
        Event::Shot(to) => {
            use board::display::{PANEL_H, PANEL_W};
            let _ = to.send(match screen.display.front_buffer() {
                Some(pixels) => pixels.iter().flat_map(|p| p.to_le_bytes()).collect(),
                None => vec![0; 2 * PANEL_W * PANEL_H],
            });
        }
    }
}

/// Holding the backspace key or the brightness does not mean the WiFi setup, nor does
/// anything in a call.
fn is_held(app: &App) -> bool {
    app.global::<KeyboardInput>().get_pressed()
        || app.global::<Backlight>().get_held()
        || app.global::<Call>().get_open()
}

fn shows_videos(app: &App) -> bool {
    #[cfg(feature = "remote")]
    if remote::shows_videos() {
        return true;
    }
    let call = app.global::<Call>();
    call.get_open() && call.get_videos()
}

/// "matrix-" and the end of the MAC address.
fn device_name() -> String {
    let mut mac = [0_u8; 6];
    unsafe { esp_efuse_mac_get_default(mac.as_mut_ptr()) };
    format!("matrix-{:02X}{:02X}", mac[4], mac[5])
}

fn log_memory() {
    let free = |caps| unsafe { heap_caps_get_free_size(caps) } / 1024;
    info!(
        "free memory: {} KB internal, {} KB PSRAM",
        free(MALLOC_CAP_INTERNAL),
        free(MALLOC_CAP_SPIRAM)
    );
}
