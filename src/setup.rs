//! The WiFi pages, and what comes after them.

use std::cell::Cell;
use std::rc::Rc;

use p4m_app::matrix::Matrix;
use p4m_app::ui::Ui;
use p4m_core::channel::Sender;
use p4m_ui::slint::{ComponentHandle, ModelRc, VecModel};
use p4m_ui::{App, Nav, Network, Page, Wifi as WifiPage, WifiStep};

use crate::codes::CodePage;
use crate::screen::Screen;
use crate::settings::WifiLogin;
use crate::wifi::{Command, Wifi, WifiEvent};
use crate::{Event, clock};

pub struct Setup {
    pub ui: Rc<Ui>,
    pub codes: CodePage,
    matrix: Matrix,
    /// The user opened the pages or picked a network, so they stay until the user
    /// is done. Otherwise the app goes on as soon as there is a connection.
    in_use: Rc<Cell<bool>>,
    #[cfg(feature = "remote")]
    events: Sender<Event>,
}

impl Setup {
    pub fn new(app: &App, wifi: &Wifi, matrix: Matrix, events: Sender<Event>) -> Self {
        let in_use = Rc::new(Cell::new(false));

        let (weak, used) = (app.as_weak(), in_use.clone());
        let ui = Ui::new(app, matrix.clone(), move || {
            let Some(app) = weak.upgrade() else { return };
            used.set(true);
            app.global::<Nav>().set_page(Page::Wifi);
            let page = app.global::<WifiPage>();
            page.set_can_close(true);
            page.invoke_rescan();
        });
        connect(app, wifi, &in_use, &ui);
        Self {
            ui,
            codes: CodePage::new(app, events.clone()),
            matrix,
            in_use,
            #[cfg(feature = "remote")]
            events,
        }
    }

    /// Somebody uses the display: a finger is on it, a phone is in front of the camera, or
    /// looks at the page of the setup network. The last two end by themselves.
    pub fn keeps_awake(&self, screen: &Screen) -> bool {
        let wifi = screen.app.global::<WifiPage>();
        screen.is_touched() || wifi.get_step() == WifiStep::Code || !wifi.get_setup_ap().is_empty()
    }

    pub fn show(&self, app: &App, event: WifiEvent) {
        let page = app.global::<WifiPage>();
        match event {
            WifiEvent::NeedsSetup => page.set_step(WifiStep::Scan),
            WifiEvent::Connecting(ssid) => {
                page.set_connected(false);
                page.set_ssid(ssid.into());
                // A retry in the background does not take the error off the screen, nor
                // the code that somebody holds up.
                if !matches!(page.get_step(), WifiStep::Failure | WifiStep::Code) {
                    page.set_step(WifiStep::Connecting);
                }
            }
            WifiEvent::Connected { ssid, ip } => {
                #[cfg(feature = "remote")]
                crate::remote::start_server(self.events.clone(), self.matrix.clone());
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
            WifiEvent::Failed(_) if page.get_step() == WifiStep::Code => {}
            WifiEvent::Failed(reason) => {
                page.set_error(reason.text().into());
                page.set_step(WifiStep::Failure);
            }
            WifiEvent::Networks(networks) => {
                let rows = networks.into_iter().map(|n| Network {
                    ssid: n.ssid.into(),
                    rssi: n.rssi,
                    secure: n.secure,
                });
                page.set_networks(ModelRc::new(VecModel::from_iter(rows)));
                if page.get_step() == WifiStep::Scan {
                    page.set_step(WifiStep::List);
                }
            }
            WifiEvent::SetupAp(name) => page.set_setup_ap(name.unwrap_or_default().into()),
        }
    }
}

/// What the buttons do.
fn connect(app: &App, wifi: &Wifi, in_use: &Rc<Cell<bool>>, ui: &Rc<Ui>) {
    let page = app.global::<WifiPage>();

    let (weak, radio) = (app.as_weak(), wifi.clone());
    page.on_rescan(move || {
        if let Some(app) = weak.upgrade() {
            app.global::<WifiPage>().set_step(WifiStep::Scan);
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
            let page = app.global::<WifiPage>();
            page.set_ssid(ssid.clone());
            page.set_step(WifiStep::Connecting);
        }
        radio.send(Command::Join(WifiLogin {
            ssid: ssid.into(),
            password: password.into(),
        }));
    });
}
