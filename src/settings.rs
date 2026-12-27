//! Small settings in NVS. Each user of the settings opens its own handle; the
//! partition can only be taken once.

use std::sync::OnceLock;

use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs, NvsDefault};
use esp_idf_svc::sys::EspError;
use log::{error, info};

const NAMESPACE: &str = "matrix";
const WIFI_SSID: &str = "wifi_ssid";
const WIFI_PASSWORD: &str = "wifi_psk";
const BRIGHTNESS: &str = "bright";
const SPEAKER: &str = "speaker";
const MICROPHONE: &str = "microphone";
const DO_NOT_DISTURB: &str = "dnd";
const AUTO_SLEEP: &str = "auto_sleep";

static PARTITION: OnceLock<EspDefaultNvsPartition> = OnceLock::new();

pub struct Settings(EspNvs<NvsDefault>);

/// The WiFi password never goes into the log, so there is no `Debug`.
pub struct WifiLogin {
    pub ssid: String,
    pub password: String,
}

impl Settings {
    pub fn open() -> Result<Self, EspError> {
        let partition = match PARTITION.get() {
            Some(p) => p.clone(),
            None => {
                let p = EspDefaultNvsPartition::take()?;
                PARTITION.get_or_init(|| p).clone()
            }
        };
        let settings = Self(EspNvs::new(partition.clone(), NAMESPACE, true)?);
        // The display firmware that was on this board before kept its login in
        // the same partition: take it over once.
        if settings.0.get_u8("taken_over")?.is_none() {
            if let Ok(old) = EspNvs::new(partition, "r2cd", false)
                && let Some(login) = read_login(&old)
            {
                info!("taking over the WiFi login for {}", login.ssid);
                settings.save_wifi(&login);
            }
            settings.0.set_u8("taken_over", 1)?;
        }
        Ok(settings)
    }

    pub fn wifi(&self) -> Option<WifiLogin> {
        read_login(&self.0)
    }

    pub fn save_wifi(&self, login: &WifiLogin) {
        let saved = self
            .0
            .set_str(WIFI_SSID, &login.ssid)
            .and_then(|_| self.0.set_str(WIFI_PASSWORD, &login.password));
        if let Err(e) = saved {
            error!("saving the WiFi login: {e}");
        }
    }

    pub fn save_brightness(&self, percent: u32) {
        self.save_level(BRIGHTNESS, percent);
    }

    pub fn brightness(&self) -> u32 {
        self.level(BRIGHTNESS, 80).max(5)
    }

    pub fn save_speaker(&self, percent: u32) {
        self.save_level(SPEAKER, percent);
    }

    pub fn speaker(&self) -> u32 {
        self.level(SPEAKER, 60)
    }

    pub fn save_microphone(&self, percent: u32) {
        self.save_level(MICROPHONE, percent);
    }

    pub fn microphone(&self) -> u32 {
        self.level(MICROPHONE, 75)
    }

    pub fn save_do_not_disturb(&self, on: bool) {
        match self.0.set_u8(DO_NOT_DISTURB, on.into()) {
            Ok(()) => info!("do not disturb is stored: {on}"),
            Err(e) => error!("saving {DO_NOT_DISTURB}: {e}"),
        }
    }

    pub fn do_not_disturb(&self) -> bool {
        self.0.get_u8(DO_NOT_DISTURB).ok().flatten() == Some(1)
    }

    pub fn save_auto_sleep(&self, minutes: u8) {
        match self.0.set_u8(AUTO_SLEEP, minutes) {
            Ok(()) => info!("sleep after {minutes} min is stored"),
            Err(e) => error!("saving {AUTO_SLEEP}: {e}"),
        }
    }

    /// Minutes without any use until the display sleeps; 0 is never.
    pub fn auto_sleep(&self) -> u8 {
        self.0.get_u8(AUTO_SLEEP).ok().flatten().unwrap_or(5)
    }

    fn save_level(&self, name: &str, percent: u32) {
        match self.0.set_u8(name, percent.min(100) as u8) {
            Ok(()) => info!("{name} {percent} % is stored"),
            Err(e) => error!("saving {name}: {e}"),
        }
    }

    fn level(&self, name: &str, normal: u8) -> u32 {
        let stored = self.0.get_u8(name).ok().flatten();
        stored.unwrap_or(normal).min(100).into()
    }
}

fn read_login(nvs: &EspNvs<NvsDefault>) -> Option<WifiLogin> {
    let mut buffer = [0; 128];
    let ssid = nvs.get_str(WIFI_SSID, &mut buffer).ok()??.to_string();
    let password = nvs
        .get_str(WIFI_PASSWORD, &mut buffer)
        .ok()?
        .unwrap_or("")
        .to_string();
    (!ssid.is_empty()).then_some(WifiLogin { ssid, password })
}
