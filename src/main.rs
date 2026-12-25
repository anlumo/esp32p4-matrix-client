//! Matrix client for the Waveshare ESP32-P4-WIFI6-Touch-LCD-7.
//!
//! The main task owns the screens. Everything else runs in its own task and
//! reports with an [`Event`].

mod board;
mod calls;
mod clock;
mod http;
mod matrix;
mod net;
mod portal;
#[cfg(feature = "remote")]
mod remote;
mod screen;
mod settings;
mod tasks;
mod videos;
mod wifi;

use p4m_core::channel::{RecvTimeoutError, channel};
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use esp_idf_svc::sys::*;
use log::{error, info};
use p4m_app::matrix::{Matrix, Update};
use p4m_app::ui::Ui;
use p4m_ui::slint::{ComponentHandle, ModelRc, VecModel};
use p4m_ui::{
    App, Backlight, Call, DoNotDisturb, KeyboardInput, Nav, Network, Page, Volume, WifiStep,
};

use board::audio;
use board::display::{Display, set_backlight};
use screen::Screen;
use settings::{Settings, WifiLogin};
use wifi::{Command, Wifi, WifiEvent};

mod app_desc {
    #![allow(unexpected_cfgs)]
    esp_idf_svc::sys::esp_app_desc!();
}

pub enum Event {
    /// The finger, as a point of the picture; `None` when it was lifted.
    Touch(Option<(u16, u16)>),
    Wifi(WifiEvent),
    Matrix(Update),
    /// The pixels on the glass, for a screenshot.
    #[cfg(feature = "remote")]
    Shot(p4m_core::channel::Sender<Vec<u8>>),
    /// What the camera sees, to lie on top of the screen.
    Preview(Option<board::ppa::Picture>),
    /// The video of somebody else, to lie on top of the screen.
    Shared(Option<std::sync::Arc<board::ppa::Shared>>),
}

fn main() {
    link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    info!("=== Matrix client {} ===", env!("CARGO_PKG_VERSION"));
    clock::start_at_build_time();
    p4m_livekit::aes::use_hardware(board::gcm::hardware);

    let settings = Settings::open().expect("open the settings");
    let display = Display::new().expect("set up the display");
    let mut screen = Screen::new(display);
    screen.update();
    set_backlight(settings.brightness());
    info!(
        "first picture is on the glass, brightness {} %",
        settings.brightness()
    );
    connect_settings(&screen.app);

    let (events, inbox) = channel();
    info!("I2C devices: {:02X?}", board::scan_i2c());
    board::ov5647::switch_off();
    if let Err(e) = audio::start(settings.speaker(), settings.microphone()) {
        error!("no audio: {e}");
    }
    if let Err(e) = board::touch::start(events.clone()) {
        error!("no touch: {e}");
    }
    #[cfg(feature = "remote")]
    remote::start_console(events.clone());
    let matrix = matrix::start(device_name(), events.clone()).expect("open the storage");
    let wifi = wifi::start(settings, device_name(), events.clone());
    let setup = Setup::new(&screen.app, &wifi, matrix);
    log_memory();

    // The main loop feeds the watchdog; a stuck one restarts the board.
    unsafe { esp_task_wdt_add(core::ptr::null_mut()) };
    let mut memory_logged = Instant::now();
    let mut sleep = Duration::ZERO;
    loop {
        unsafe { esp_task_wdt_reset() };
        let mut next = match inbox.recv_timeout(sleep.min(Duration::from_secs(2))) {
            Ok(event) => Some(event),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => unreachable!("main holds a sender"),
        };
        while let Some(event) = next {
            match event {
                Event::Touch(point) => screen.touch(point),
                Event::Wifi(event) => {
                    #[cfg(feature = "remote")]
                    if matches!(event, WifiEvent::Connected { .. }) {
                        remote::start_server(events.clone(), setup.matrix.clone());
                    }
                    setup.show(&screen.app, event);
                }
                Event::Matrix(update) => setup.ui.update(update),
                Event::Preview(picture) => screen.set_preview(picture),
                Event::Shared(picture) => screen.set_shared(picture),
                #[cfg(feature = "remote")]
                Event::Shot(to) => {
                    let pixels = screen.display.front_buffer();
                    let _ = to.send(pixels.iter().flat_map(|p| p.to_le_bytes()).collect());
                }
            }
            next = inbox.try_recv().ok();
        }
        // Holding the backspace key or the brightness is not meant, nor anything in a call.
        let held = screen.app.global::<KeyboardInput>().get_pressed()
            || screen.app.global::<Backlight>().get_held()
            || screen.app.global::<Call>().get_open();
        if screen.long_press() && !held {
            info!("long press: WiFi setup");
            screen.app.global::<Nav>().invoke_show_wifi();
        }
        let call = screen.app.global::<Call>();
        let visible = call.get_open() && call.get_videos();
        #[cfg(feature = "remote")]
        let visible = visible || remote::shows_videos();
        drop(call);
        if !visible {
            // The next one can still be on its way when the user looks at the chats.
            screen.hide_videos();
        }
        sleep = screen.update();
        if memory_logged.elapsed() > Duration::from_secs(60) {
            memory_logged = Instant::now();
            log_memory();
        }
    }
}

/// The sliders and the switch in the menu.
fn connect_settings(app: &App) {
    let backlight = app.global::<Backlight>();
    let volume = app.global::<Volume>();
    backlight.on_show(|percent| set_backlight(percent as u32));
    volume.on_show_speaker(|percent| {
        if let Some(audio) = audio::audio() {
            audio.set_speaker(percent as u32);
        }
    });
    volume.on_show_microphone(|percent| {
        if let Some(audio) = audio::audio() {
            audio.set_microphone(percent as u32);
        }
    });
    let settings = match Settings::open() {
        Ok(settings) => Rc::new(settings),
        Err(e) => return error!("no settings for the menu: {e}"),
    };
    backlight.set_percent(settings.brightness() as i32);
    volume.set_speaker(settings.speaker() as i32);
    volume.set_microphone(settings.microphone() as i32);
    let quiet = app.global::<DoNotDisturb>();
    quiet.set_on(settings.do_not_disturb());
    let to = settings.clone();
    quiet.on_keep(move |on| to.save_do_not_disturb(on));
    let to = settings.clone();
    backlight.on_keep(move |percent| to.save_brightness(percent as u32));
    let to = settings.clone();
    volume.on_keep_speaker(move |percent| {
        to.save_speaker(percent as u32);
        audio::chime();
    });
    volume.on_keep_microphone(move |percent| settings.save_microphone(percent as u32));
}

/// The WiFi pages, and what comes after them.
struct Setup {
    ui: Rc<Ui>,
    matrix: Matrix,
    /// The user opened the pages or picked a network, so they stay until the user
    /// is done. Otherwise the app goes on as soon as there is a connection.
    in_use: Rc<Cell<bool>>,
}

impl Setup {
    fn new(app: &App, wifi: &Wifi, matrix: Matrix) -> Self {
        let in_use = Rc::new(Cell::new(false));
        let page = app.global::<p4m_ui::Wifi>();

        let (weak, used) = (app.as_weak(), in_use.clone());
        let ui = Ui::new(app, matrix.clone(), move || {
            let Some(app) = weak.upgrade() else { return };
            used.set(true);
            app.global::<Nav>().set_page(Page::Wifi);
            let page = app.global::<p4m_ui::Wifi>();
            page.set_can_close(true);
            page.invoke_rescan();
        });

        let (weak, radio) = (app.as_weak(), wifi.clone());
        page.on_rescan(move || {
            if let Some(app) = weak.upgrade() {
                app.global::<p4m_ui::Wifi>().set_step(WifiStep::Scan);
            }
            radio.send(Command::Scan);
        });

        let (radio, used, next) = (wifi.clone(), in_use.clone(), ui.clone());
        page.on_close(move || {
            used.set(false);
            // Without a connection the WiFi task goes back to the stored network.
            radio.send(Command::Close);
            next.proceed();
        });

        let (weak, radio, used) = (app.as_weak(), wifi.clone(), in_use.clone());
        page.on_join(move |ssid, password| {
            used.set(true);
            if let Some(app) = weak.upgrade() {
                let page = app.global::<p4m_ui::Wifi>();
                page.set_ssid(ssid.clone());
                page.set_step(WifiStep::Connecting);
            }
            radio.send(Command::Join(WifiLogin {
                ssid: ssid.into(),
                password: password.into(),
            }));
        });
        Self { ui, matrix, in_use }
    }

    fn show(&self, app: &App, event: WifiEvent) {
        let page = app.global::<p4m_ui::Wifi>();
        match event {
            WifiEvent::NeedsSetup => page.set_step(WifiStep::Scan),
            WifiEvent::Connecting(ssid) => {
                page.set_connected(false);
                page.set_ssid(ssid.into());
                // A retry in the background does not take the error off the screen.
                if page.get_step() != WifiStep::Failure {
                    page.set_step(WifiStep::Connecting);
                }
            }
            WifiEvent::Connected { ssid, ip } => {
                page.set_ssid(ssid.into());
                page.set_ip(ip.into());
                page.set_connected(true);
                page.set_step(WifiStep::Success);
                clock::start_sync();
                self.matrix.network_is_up();
                if app.global::<Nav>().get_page() == Page::Wifi && !self.in_use.get() {
                    self.ui.proceed();
                }
            }
            WifiEvent::Failed(reason) => {
                page.set_error(reason.text().into());
                page.set_step(WifiStep::Failure);
            }
            WifiEvent::Networks(networks) => {
                let rows: Vec<Network> = networks
                    .into_iter()
                    .map(|n| Network {
                        ssid: n.ssid.into(),
                        rssi: n.rssi,
                        secure: n.secure,
                    })
                    .collect();
                page.set_networks(ModelRc::new(VecModel::from(rows)));
                if page.get_step() == WifiStep::Scan {
                    page.set_step(WifiStep::List);
                }
            }
            WifiEvent::SetupAp(name) => page.set_setup_ap(name.unwrap_or_default().into()),
        }
    }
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
