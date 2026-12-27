//! WiFi through the ESP32-C6 (ESP-Hosted).
//!
//! One task owns the radio: calls to it travel to the C6 and can take seconds,
//! which the user interface must not wait for. It gets commands from the screens
//! and the setup page, and reports back with [`WifiEvent`]s.
//!
//! Without a stored login it also opens a setup network with a web page
//! (`portal.rs`). The radio cannot search for networks while that is up, so it is
//! switched off for every search.

use core::ffi::{c_char, c_void};
use p4m_core::channel::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::modem::Modem;
use esp_idf_svc::sys::*;
use esp_idf_svc::wifi::EspWifi;
use log::{error, info, warn};
use p4m_core::portal::Status as PortalStatus;
use p4m_core::wifi::{FailReason, JoinGuard, Network, REASON_TIMEOUT, backoff_ms};

use crate::Event;
use crate::board::check;
use crate::portal;
use crate::settings::{Settings, WifiLogin};

/// An attempt that reported neither success nor failure by then has failed.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(20);
const SCAN_TIMEOUT: Duration = Duration::from_secs(12);
/// While the user picks a network, the old one is not tried again.
const SCAN_PAUSE: Duration = Duration::from_secs(60);
/// The setup network is open, so it goes away this long after somebody last used it.
/// "Neu suchen" brings it back.
const SETUP_AP_LIFETIME: Duration = Duration::from_secs(300);
/// Time for the phone to load the page that says it worked.
const SETUP_AP_GRACE: Duration = Duration::from_secs(15);
const MAX_NETWORKS: usize = 20;

pub enum Command {
    Scan,
    Join(WifiLogin),
    /// The user left the setup: go back to the stored network.
    Close,
    /// The radio may sleep between the beacons of the router. That costs 100 ms and more
    /// for each packet that arrives.
    SavePower(bool),
    /// Be without a network for this long.
    #[cfg(feature = "remote")]
    Interrupt(Duration),
}

#[derive(Debug, Clone)]
pub enum WifiEvent {
    /// There is no login: the user has to pick a network.
    NeedsSetup,
    Connecting(String),
    Connected {
        ssid: String,
        ip: String,
    },
    Failed(FailReason),
    Networks(Vec<Network>),
    /// Name of the setup network while it is up.
    SetupAp(Option<String>),
}

enum Message {
    Command(Command),
    ScanDone,
    GotIp(String),
    LostIp,
    Disconnected(u16),
    /// A phone has joined the setup network or looks at its page.
    SetupUsed,
}

/// There is an address, and nothing about the connection is going on.
static CONNECTED: AtomicBool = AtomicBool::new(false);

pub fn is_connected() -> bool {
    CONNECTED.load(Ordering::Relaxed)
}

static MESSAGES: OnceLock<Sender<Message>> = OnceLock::new();

/// Sends commands to the WiFi task.
#[derive(Clone)]
pub struct Wifi(Sender<Message>);

impl Wifi {
    pub fn send(&self, command: Command) {
        let _ = self.0.send(Message::Command(command));
    }
}

/// Somebody looks at the page of the setup network.
pub fn setup_used() {
    post(Message::SetupUsed);
}

/// For tests of what happens then.
#[cfg(feature = "remote")]
pub fn interrupt(time: Duration) {
    if let Some(messages) = MESSAGES.get() {
        // The answer to the command still has to get out.
        std::thread::sleep(Duration::from_millis(100));
        let _ = messages.send(Message::Command(Command::Interrupt(time)));
    }
}

pub fn start(settings: Settings, name: String, events: Sender<Event>) -> Wifi {
    let (tx, rx) = channel();
    let wifi = Wifi(tx.clone());
    MESSAGES.set(tx).ok().expect("the WiFi task starts once");
    let for_portal = wifi.clone();
    std::thread::Builder::new()
        .name("wifi".into())
        .stack_size(12 * 1024)
        .spawn(
            move || match Task::new(settings, name, events, for_portal) {
                Ok(mut task) => task.run(rx),
                Err(e) => error!("no WiFi: {e}"),
            },
        )
        .expect("start the WiFi task");
    wifi
}

struct Task {
    /// Keeps the driver alive.
    _driver: EspWifi<'static>,
    settings: Settings,
    setup_ssid: String,
    events: Sender<Event>,
    wifi: Wifi,

    login: Option<WifiLogin>,
    /// The login has worked and is stored. A mistyped password must not replace
    /// one that works.
    proven: bool,
    connected: bool,
    guard: JoinGuard,
    attempt_since: Option<Instant>,
    retry_at: Option<Instant>,
    /// Disconnects up to this time are our own doing.
    ignore_disconnect_until: Instant,
    scan_since: Option<Instant>,
    /// When the setup network goes away; `None` while there is none.
    setup_ap_until: Option<Instant>,
    /// Networks of the last search and their channels, the strongest first.
    channels: Vec<(String, u8)>,
}

impl Task {
    fn new(
        settings: Settings,
        name: String,
        events: Sender<Event>,
        wifi: Wifi,
    ) -> Result<Self, EspError> {
        let event_loop = EspSystemEventLoop::take()?;
        unsafe {
            for (base, handler) in [
                (WIFI_EVENT, on_wifi_event as EventHandler),
                (IP_EVENT, on_ip_event as EventHandler),
            ] {
                check(
                    esp_event_handler_register(
                        base,
                        ESP_EVENT_ANY_ID,
                        Some(handler),
                        core::ptr::null_mut(),
                    ),
                    "WiFi events",
                )?;
            }
            check(esp_hosted_connect_to_slave(), "connection to the ESP32-C6")?;
        }
        // The driver keeps no login of its own: ours in the settings is the only
        // one, and only this task connects.
        let mut driver = EspWifi::new(unsafe { Modem::steal() }, event_loop, None)?;
        check(
            unsafe { esp_wifi_set_mode(wifi_mode_t_WIFI_MODE_STA) },
            "WiFi mode",
        )?;
        driver.start()?;
        // Power saving costs 100 ms per packet.
        let _ = check(
            unsafe { esp_wifi_set_ps(wifi_ps_type_t_WIFI_PS_NONE) },
            "WiFi power saving",
        );
        info!("WiFi started");
        Ok(Self {
            _driver: driver,
            settings,
            setup_ssid: format!("{name}-setup"),
            events,
            wifi,
            login: None,
            proven: false,
            connected: false,
            guard: JoinGuard::default(),
            attempt_since: None,
            retry_at: None,
            ignore_disconnect_until: Instant::now(),
            scan_since: None,
            setup_ap_until: None,
            channels: Vec::new(),
        })
    }

    fn run(&mut self, messages: Receiver<Message>) {
        match self.settings.wifi() {
            Some(login) => self.join(login, true),
            None => {
                self.report(WifiEvent::NeedsSetup);
                // The C6 may still join the last network it knew by itself.
                self.disconnect();
                self.scan();
            }
        }
        loop {
            match messages.recv_timeout(Duration::from_millis(200)) {
                Ok(message) => self.handle(message),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.tick();
        }
    }

    fn report(&self, event: WifiEvent) {
        let status = match &event {
            WifiEvent::Connecting(ssid) => Some(PortalStatus::Connecting(ssid.clone())),
            WifiEvent::Connected { ip, .. } => Some(PortalStatus::Connected(ip.clone())),
            WifiEvent::Failed(reason) => Some(PortalStatus::Failed(reason.text().into())),
            _ => None,
        };
        if let Some(status) = status {
            portal::set_status(status);
        }
        let _ = self.events.send(Event::Wifi(event));
    }

    fn handle(&mut self, message: Message) {
        match message {
            Message::Command(Command::Scan) => self.scan(),
            Message::Command(Command::Join(login)) => self.join(login, false),
            Message::Command(Command::Close) => {
                if !self.connected
                    && let Some(login) = self.settings.wifi()
                {
                    self.join(login, true);
                }
            }
            Message::Command(Command::SavePower(on)) => {
                let how = match on {
                    true => wifi_ps_type_t_WIFI_PS_MAX_MODEM,
                    false => wifi_ps_type_t_WIFI_PS_NONE,
                };
                let _ = check(unsafe { esp_wifi_set_ps(how) }, "WiFi power saving");
            }
            #[cfg(feature = "remote")]
            Message::Command(Command::Interrupt(time)) => {
                self.disconnect();
                self.retry_at = Some(Instant::now() + time);
            }
            Message::ScanDone => self.finish_scan(),
            Message::GotIp(ip) => {
                let ssid = self.login.as_ref().map_or("", |l| &l.ssid).to_string();
                info!("connected to {ssid}, address {ip}");
                self.connected = true;
                CONNECTED.store(true, Ordering::Relaxed);
                if !self.proven
                    && let Some(login) = &self.login
                {
                    self.settings.save_wifi(login);
                    self.proven = true;
                }
                self.guard.reset();
                self.attempt_since = None;
                self.retry_at = None;
                if let Some(until) = &mut self.setup_ap_until {
                    *until = Instant::now() + SETUP_AP_GRACE;
                }
                self.report(WifiEvent::Connected { ssid, ip });
            }
            // Also comes minutes after a disconnect that was already dealt with.
            Message::LostIp if self.connected => self.lost(REASON_TIMEOUT),
            Message::LostIp => {}
            Message::Disconnected(code) => {
                if Instant::now() >= self.ignore_disconnect_until {
                    self.lost(code);
                }
            }
            Message::SetupUsed => self.keep_setup_ap(),
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if self
            .attempt_since
            .is_some_and(|t| now - t > ATTEMPT_TIMEOUT)
        {
            self.disconnect();
            self.lost(REASON_TIMEOUT);
        }
        if self.scan_since.is_some_and(|t| now - t > SCAN_TIMEOUT) {
            warn!("the search for networks did not finish");
            self.scan_since = None;
            self.after_scan(Vec::new());
        }
        if self.retry_at.is_some_and(|t| now >= t) && self.scan_since.is_none() {
            self.connect();
        }
        if self.setup_ap_until.is_some_and(|t| now >= t) {
            self.stop_setup_ap();
        }
    }

    fn join(&mut self, login: WifiLogin, proven: bool) {
        // The password stays out of the log.
        info!("joining {}", login.ssid);
        self.disconnect();
        self.guard.reset();
        self.login = Some(login);
        self.proven = proven;
        self.keep_setup_ap();
        self.connect();
    }

    fn connect(&mut self) {
        let Some(login) = &self.login else { return };
        unsafe {
            let mut config: wifi_config_t = core::mem::zeroed();
            copy(&mut config.sta.ssid, &login.ssid);
            copy(&mut config.sta.password, &login.password);
            if self.setup_ap_until.is_some() {
                // The radio is only on one channel at a time. A search through all of
                // them would take the setup network away from the phone.
                config.sta.channel = self.channel(&login.ssid);
            }
            let _ = check(
                esp_wifi_set_config(wifi_interface_t_WIFI_IF_STA, &mut config),
                "WiFi login",
            );
            let _ = check(esp_wifi_connect(), "WiFi connection");
        }
        self.retry_at = None;
        self.attempt_since = Some(Instant::now());
        self.report(WifiEvent::Connecting(login.ssid.clone()));
    }

    fn disconnect(&mut self) {
        self.connected = false;
        CONNECTED.store(false, Ordering::Relaxed);
        self.attempt_since = None;
        self.retry_at = None;
        self.ignore_disconnect_until = Instant::now() + Duration::from_millis(1500);
        unsafe { esp_wifi_disconnect() };
    }

    fn lost(&mut self, code: u16) {
        if self.login.is_none() {
            return;
        }
        // Without this the driver tries again by itself.
        self.disconnect();
        let reason = self.guard.failed(code);
        if let Some(reason) = reason
            && !self.proven
            && self.setup_ap_until.is_some()
        {
            // Every attempt disturbs the setup network, and the user needs it now to
            // enter another password.
            warn!("WiFi attempt failed (code {code}), waiting for another login");
            return self.report(WifiEvent::Failed(reason));
        }
        let wait = Duration::from_millis(backoff_ms(self.guard.failures()));
        warn!(
            "WiFi attempt {} failed (code {code}), next one in {wait:?}",
            self.guard.failures()
        );
        self.retry_at = Some(Instant::now() + wait);
        if let Some(reason) = reason {
            self.report(WifiEvent::Failed(reason));
        }
    }

    fn scan(&mut self) {
        if self.scan_since.is_some() {
            return;
        }
        if !self.connected {
            // No search while an attempt is running.
            self.disconnect();
        }
        if self.setup_ap_until.is_some() {
            self.set_mode(wifi_mode_t_WIFI_MODE_STA);
        }
        let config: wifi_scan_config_t = unsafe { core::mem::zeroed() };
        match check(
            unsafe { esp_wifi_scan_start(&config, false) },
            "search for networks",
        ) {
            Ok(()) => self.scan_since = Some(Instant::now()),
            Err(_) => self.after_scan(Vec::new()),
        }
    }

    fn finish_scan(&mut self) {
        // The driver also reports the searches of its own connection attempts.
        if self.scan_since.take().is_none() {
            return;
        }
        let mut count = 0_u16;
        let mut found: Vec<wifi_ap_record_t> = Vec::new();
        unsafe {
            esp_wifi_scan_get_ap_num(&mut count);
            found.resize(count.into(), core::mem::zeroed());
            if count > 0 {
                let _ = check(
                    esp_wifi_scan_get_ap_records(&mut count, found.as_mut_ptr()),
                    "found networks",
                );
            }
        }
        found.truncate(count.into());
        found.sort_by_key(|r| core::cmp::Reverse(r.rssi));
        let mut networks: Vec<Network> = Vec::new();
        self.channels.clear();
        for record in &found {
            let ssid = text(&record.ssid);
            if !ssid.is_empty() && !networks.iter().any(|n| n.ssid == ssid) {
                self.channels.push((ssid.clone(), record.primary));
                networks.push(Network {
                    ssid,
                    rssi: record.rssi.into(),
                    secure: record.authmode != wifi_auth_mode_t_WIFI_AUTH_OPEN,
                });
            }
        }
        networks.truncate(MAX_NETWORKS);
        info!("{} networks found", networks.len());
        self.after_scan(networks);
    }

    fn after_scan(&mut self, networks: Vec<Network>) {
        portal::set_networks(networks.clone());
        self.report(WifiEvent::Networks(networks));
        if self.settings.wifi().is_none() {
            self.start_setup_ap();
        } else if !self.connected {
            self.retry_at = Some(Instant::now() + SCAN_PAUSE);
        }
    }

    fn set_mode(&self, mode: wifi_mode_t) {
        let _ = check(unsafe { esp_wifi_set_mode(mode) }, "WiFi mode");
    }

    /// Where the last search found this network, or 0.
    fn channel(&self, ssid: &str) -> u8 {
        let mut found = self.channels.iter();
        found.find(|(name, _)| name == ssid).map_or(0, |(_, c)| *c)
    }

    /// The setup network is in use. After a success it only stays for the last page.
    fn keep_setup_ap(&mut self) {
        if !self.connected
            && let Some(until) = &mut self.setup_ap_until
        {
            *until = Instant::now() + SETUP_AP_LIFETIME;
        }
    }

    fn start_setup_ap(&mut self) {
        // It has to move to the channel of the network that the display joins, and not
        // every phone follows. The strongest one is most likely that of the user.
        let channel = self.channels.first().map_or(1, |(_, channel)| *channel);
        self.set_mode(wifi_mode_t_WIFI_MODE_APSTA);
        let started = unsafe {
            let mut config: wifi_config_t = core::mem::zeroed();
            copy(&mut config.ap.ssid, &self.setup_ssid);
            config.ap.ssid_len = self.setup_ssid.len() as u8;
            config.ap.authmode = wifi_auth_mode_t_WIFI_AUTH_OPEN;
            config.ap.max_connection = 4;
            config.ap.channel = channel;
            check(
                esp_wifi_set_config(wifi_interface_t_WIFI_IF_AP, &mut config),
                "setup network",
            )
        };
        if started.is_err() {
            return;
        }
        if self.setup_ap_until.is_none() {
            portal::start(self.wifi.clone());
        }
        self.setup_ap_until = Some(Instant::now() + SETUP_AP_LIFETIME);
        info!("setup network {} is up, channel {channel}", self.setup_ssid);
        self.report(WifiEvent::SetupAp(Some(self.setup_ssid.clone())));
    }

    fn stop_setup_ap(&mut self) {
        self.setup_ap_until = None;
        portal::stop();
        self.set_mode(wifi_mode_t_WIFI_MODE_STA);
        info!("setup network is off");
        self.report(WifiEvent::SetupAp(None));
    }
}

type EventHandler = unsafe extern "C" fn(*mut c_void, esp_event_base_t, i32, *mut c_void);

fn post(message: Message) {
    if let Some(tx) = MESSAGES.get() {
        let _ = tx.send(message);
    }
}

#[allow(non_upper_case_globals)]
unsafe extern "C" fn on_wifi_event(
    _: *mut c_void,
    _: esp_event_base_t,
    id: i32,
    data: *mut c_void,
) {
    match id as u32 {
        wifi_event_t_WIFI_EVENT_STA_DISCONNECTED => {
            let event = unsafe { &*(data as *const wifi_event_sta_disconnected_t) };
            post(Message::Disconnected(event.reason.into()));
        }
        wifi_event_t_WIFI_EVENT_SCAN_DONE => post(Message::ScanDone),
        wifi_event_t_WIFI_EVENT_AP_STACONNECTED => post(Message::SetupUsed),
        _ => {}
    }
}

#[allow(non_upper_case_globals)]
unsafe extern "C" fn on_ip_event(_: *mut c_void, _: esp_event_base_t, id: i32, data: *mut c_void) {
    match id as u32 {
        ip_event_t_IP_EVENT_STA_GOT_IP => {
            let event = unsafe { &*(data as *const ip_event_got_ip_t) };
            let ip = std::net::Ipv4Addr::from(event.ip_info.ip.addr.to_le_bytes());
            post(Message::GotIp(ip.to_string()));
        }
        ip_event_t_IP_EVENT_STA_LOST_IP => post(Message::LostIp),
        _ => {}
    }
}

/// Text from a C buffer that is only terminated when it is not full.
fn text(buffer: &[c_char]) -> String {
    let bytes: Vec<u8> = buffer
        .iter()
        .map(|&c| c as u8)
        .take_while(|&c| c != 0)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn copy(buffer: &mut [c_char], s: &str) {
    for (to, from) in buffer.iter_mut().zip(s.bytes()) {
        *to = from as c_char;
    }
}
