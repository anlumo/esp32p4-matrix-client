//! The call on the screens: rings, shows who is there, and passes on what the user does.

use std::cell::RefCell;
use std::rc::{self, Rc};
use std::time::{Duration, Instant};

use p4m_core::quiet::{Allowed, Cause, allowed};
use p4m_ui::slint::{ComponentHandle, Timer, TimerMode, Weak};
use p4m_ui::{App, Call, CallCamera, CallStep, DoNotDisturb, Volume};

use crate::calls::{CameraState, Ending, Phase, View};
use crate::matrix::Matrix;
use crate::ui::{disc, initials, room_name};

/// So long the screen says why a call is over.
const OVER: Duration = Duration::from_secs(3);
/// Somebody may be in another room and wants to know who it was.
const MISSED: Duration = Duration::from_secs(30);
/// One round of the ringing (`Tone::Ring`).
const RING: Duration = Duration::from_secs(3);
const NEWS: Duration = Duration::from_secs(4);

pub struct CallUi {
    app: Weak<App>,
    matrix: Matrix,
    this: rc::Weak<Self>,
    /// Somebody calls, whether that is on the screen or not.
    incoming: RefCell<Option<View>>,
    shown: RefCell<Option<View>>,
    asking: Timer,
    clock: Timer,
    closing: Timer,
    news: Timer,
}

/// The one place that decides whether an incoming call may ring and take over the
/// screen. Otherwise only its chat shows that there is a call.
fn may_ring(app: &App) -> Allowed {
    let quiet = app.global::<DoNotDisturb>().get_on();
    allowed(Cause::IncomingCall, quiet)
}

impl CallUi {
    pub fn new(app: &App, matrix: Matrix) -> Rc<Self> {
        let ui = Rc::new_cyclic(|this| Self {
            app: app.as_weak(),
            matrix,
            this: this.clone(),
            incoming: Default::default(),
            shown: Default::default(),
            asking: Default::default(),
            clock: Default::default(),
            closing: Default::default(),
            news: Default::default(),
        });
        let page = app.global::<Call>();
        let to = ui.matrix.clone();
        page.on_accept(move |camera| to.accept_call(camera));
        let to = ui.matrix.clone();
        page.on_switch_camera(move |on| to.camera(on));
        let to = ui.matrix.clone();
        page.on_cover_screen(move |covers| to.cover_screen(covers));
        let to = ui.matrix.clone();
        page.on_decline(move || to.decline_call());
        let to = ui.matrix.clone();
        page.on_hang_up(move || to.hang_up());
        let to = ui.matrix.clone();
        page.on_mute(move |muted| to.mute(muted));

        let weak = app.as_weak();
        page.on_close(move || {
            if let Some(app) = weak.upgrade() {
                app.global::<Call>().set_step(CallStep::None);
            }
        });

        // The same setting as in the menu.
        let weak = app.as_weak();
        page.on_show_volume(move |percent| {
            let Some(app) = weak.upgrade() else { return };
            app.global::<Call>().set_volume(percent);
            app.global::<Volume>().set_speaker(percent);
            app.global::<Volume>().invoke_show_speaker(percent);
        });
        let weak = app.as_weak();
        page.on_keep_volume(move |percent| {
            let Some(app) = weak.upgrade() else { return };
            app.global::<Volume>().invoke_keep_speaker(percent);
        });
        ui
    }

    pub fn update(&self, view: Option<View>) {
        if view.as_ref().is_some_and(|v| v.phase == Phase::Incoming) {
            self.incoming.replace(view);
            let this = self.this.clone();
            self.asking.start(TimerMode::Repeated, RING, move || {
                if let Some(this) = this.upgrade() {
                    this.ask();
                }
            });
            return self.ask();
        }
        self.asking.stop();
        self.incoming.replace(None);
        self.matrix.ring(false);
        self.display(view);
    }

    /// Before each round of the ringing: "do not disturb" can be switched in between.
    fn ask(&self) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let may = may_ring(&app);
        self.matrix.ring(may.sound);
        let view = self.incoming.borrow().clone().filter(|_| may.screen);
        let shown = self.shown.borrow().clone();
        let is_shown = shown.is_some_and(|v| v.phase == Phase::Incoming);
        if view.is_some() != is_shown {
            self.display(view);
        }
    }

    fn display(&self, view: Option<View>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let before = self.shown.replace(view.clone());
        let page = app.global::<Call>();
        let Some(view) = view else {
            return close(&page, &self.clock);
        };
        let over = matches!(view.phase, Phase::Over(_));
        if over && before.is_none() {
            // It did not ring either.
            return;
        }
        if before.as_ref().is_none_or(|b| b.room != view.room || over) {
            page.invoke_shrink(false);
        }
        self.closing.stop();
        page.set_volume(app.global::<Volume>().get_speaker());
        self.show(&page, &view);
        self.show_news(&page, before.as_ref(), &view);
        if view.phase == Phase::Talking {
            self.start_clock(&page, view.since);
        } else {
            self.clock.stop();
        }
        if over {
            let time = match view.phase {
                Phase::Over(Ending::Missed) => MISSED,
                _ => OVER,
            };
            let app = self.app.clone();
            self.closing.start(TimerMode::SingleShot, time, move || {
                if let Some(app) = app.upgrade() {
                    app.global::<Call>().set_step(CallStep::None);
                }
            });
        }
    }

    fn show(&self, page: &Call, view: &View) {
        // In a chat of two it is the name of the chat.
        let several = view.others.len() > 1 || view.others.iter().any(|name| *name != view.name);
        // With videos in a group it is whoever is shown.
        let name = view.shown.as_ref().filter(|_| several).map(|s| &s.name);
        let name = name.unwrap_or(&view.name);
        page.set_name(room_name(Some(name.clone())).into());
        page.set_initials(initials(name).into());
        page.set_disc(disc(view.room.as_str()));
        page.set_muted(view.muted);
        page.set_with_video(view.with_video);
        page.set_picture(view.shown.as_ref().is_some_and(|shown| shown.picture));
        page.set_camera(match view.camera {
            CameraState::Off | CameraState::Broken => CallCamera::Off,
            CameraState::Later => CallCamera::Later,
            CameraState::On => CallCamera::On,
        });
        page.set_state(state_text(view).into());
        page.set_others(match &view.phase {
            Phase::Incoming | Phase::Over(_) => "".into(),
            _ if several => format!("Im Gespräch: {}", view.others.join(", ")).into(),
            _ => "".into(),
        });
        page.set_step(match view.phase {
            Phase::Incoming => CallStep::Incoming,
            Phase::Calling => CallStep::Calling,
            Phase::Waiting => CallStep::Waiting,
            Phase::Connecting => CallStep::Connecting,
            Phase::Talking => CallStep::Talking,
            Phase::Interrupted => CallStep::Interrupted,
            Phase::Over(_) => CallStep::Over,
        });
    }

    /// Who came and who left, and whether the camera works. The first one is no news.
    fn show_news(&self, page: &Call, before: Option<&View>, view: &View) {
        let running = |view: &View| !matches!(view.phase, Phase::Incoming | Phase::Over(_));
        let Some(before) = before.filter(|b| running(b) && running(view)) else {
            return page.set_news("".into());
        };
        let new = |a: &View, b: &View| a.others.iter().find(|n| !b.others.contains(n)).cloned();
        let known = before.since.is_some();
        let text = match (new(view, before), new(before, view)) {
            _ if view.camera == CameraState::Broken && before.camera != view.camera => {
                "Die Kamera funktioniert nicht".into()
            }
            (Some(name), _) if known => format!("{name} ist jetzt dabei"),
            (None, Some(name)) if known => format!("{name} ist nicht mehr dabei"),
            _ => return,
        };
        page.set_news(text.into());
        let app = self.app.clone();
        self.news.start(TimerMode::SingleShot, NEWS, move || {
            if let Some(app) = app.upgrade() {
                app.global::<Call>().set_news("".into());
            }
        });
    }

    fn start_clock(&self, page: &Call, since: Option<Instant>) {
        let since = since.unwrap_or_else(Instant::now);
        page.set_duration(duration_text(since.elapsed()).into());
        if self.clock.running() {
            return;
        }
        let app = self.app.clone();
        let tick = Duration::from_secs(1);
        self.clock.start(TimerMode::Repeated, tick, move || {
            if let Some(app) = app.upgrade() {
                let page = app.global::<Call>();
                page.set_duration(duration_text(since.elapsed()).into());
            }
        });
    }
}

fn close(page: &Call, clock: &Timer) {
    clock.stop();
    page.set_step(CallStep::None);
}

fn state_text(view: &View) -> String {
    let who = view.others.first().unwrap_or(&view.name);
    match &view.phase {
        Phase::Incoming => {
            let what = match view.with_video {
                true => "ruft mit Video an",
                false => "ruft an",
            };
            match *who == view.name {
                true => what.into(),
                false => format!("{who} {what}"),
            }
        }
        Phase::Calling => "Es klingelt …".into(),
        Phase::Waiting => "Noch niemand da".into(),
        Phase::Connecting => "Wird verbunden …".into(),
        Phase::Talking => String::new(),
        Phase::Interrupted => "Verbindung unterbrochen …".into(),
        Phase::Over(ending) => match ending {
            Ending::Left => "Gespräch beendet".into(),
            Ending::Declined => "Anruf abgelehnt".into(),
            Ending::NoAnswer => "Keine Antwort".into(),
            Ending::Missed => "Anruf verpasst".into(),
            Ending::Lost => "Die Verbindung ist abgerissen".into(),
            Ending::Failed(reason) => reason.clone(),
        },
    }
}

/// "3:05", and with hours "1:03:05".
fn duration_text(time: Duration) -> String {
    let secs = time.as_secs();
    let (hours, minutes, secs) = (secs / 3600, secs / 60 % 60, secs % 60);
    match hours {
        0 => format!("{minutes}:{secs:02}"),
        _ => format!("{hours}:{minutes:02}:{secs:02}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        let text = |secs| duration_text(Duration::from_secs(secs));
        assert_eq!(text(0), "0:00");
        assert_eq!(text(185), "3:05");
        assert_eq!(text(3785), "1:03:05");
    }
}
