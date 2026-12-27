//! The settings in the menu: what they change, and where it is kept.

use std::rc::Rc;

use log::error;
use p4m_ui::slint::ComponentHandle;
use p4m_ui::{App, AutoSleep, Backlight, DoNotDisturb, Volume};

use crate::board::audio;
use crate::board::display::set_backlight;
use crate::settings::Settings;

pub fn connect(app: &App) {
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
    let sleep = app.global::<AutoSleep>();
    sleep.set_minutes(settings.auto_sleep().into());
    let to = settings.clone();
    sleep.on_keep(move |minutes| to.save_auto_sleep(minutes as u8));
    let to = settings.clone();
    backlight.on_keep(move |percent| to.save_brightness(percent as u32));
    let to = settings.clone();
    volume.on_keep_speaker(move |percent| {
        to.save_speaker(percent as u32);
        audio::chime();
    });
    volume.on_keep_microphone(move |percent| settings.save_microphone(percent as u32));
}
