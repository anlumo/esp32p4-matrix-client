//! Renders every screen to a PNG with made-up content:
//! `cargo run -p p4m-sim -- <directory>`.

use std::path::Path;

use p4m_sim::Sim;
use p4m_ui::slint::{ComponentHandle, ModelRc, VecModel};
use p4m_ui::{Call, CallStep, Network, Wifi, WifiStep};

fn main() {
    let dir = std::env::args().nth(1).unwrap_or("screenshots".into());
    let mut camera = Sim::new(Path::new(&dir));
    let app = camera.app.as_weak().unwrap();

    let wifi = app.global::<Wifi>();
    camera.shoot("wifi-1-scan");
    let networks = [
        ("Zuhause", -48, true),
        ("FRITZ!Box 7590 äöü", -61, true),
        ("Café Gäste", -70, false),
        ("A very long network name with 32", -77, true),
        ("Nachbar", -84, true),
        ("DIRECT-7F-HP OfficeJet", -86, true),
        ("weit weg", -91, true),
    ]
    .map(|(ssid, rssi, secure)| Network {
        ssid: ssid.into(),
        rssi,
        secure,
    });
    wifi.set_networks(ModelRc::new(VecModel::from(networks.to_vec())));
    wifi.set_setup_ap("matrix-9CDE-setup".into());
    wifi.set_step(WifiStep::List);
    camera.shoot("wifi-2-list");
    wifi.set_step(WifiStep::Code);
    wifi.set_code_hint("In diesem Code steht kein WLAN.".into());
    camera.shoot("wifi-2-code");
    wifi.set_step(WifiStep::List);
    camera.shoot("wifi-2-list");
    camera.tap(300.0, 84.0 + 40.0);
    camera.shoot("wifi-3-password");
    // Keys: "h", shift, "a"; the positions are those of the picture.
    for (x, y) in [(640.0, 520.0), (70.0, 600.0), (70.0, 520.0)] {
        camera.tap(x, y);
    }
    camera.shoot("wifi-4-typed");
    wifi.set_ssid("Zuhause".into());
    wifi.set_step(WifiStep::Connecting);
    camera.shoot("wifi-5-connecting");
    wifi.set_ip("192.168.0.120".into());
    wifi.set_step(WifiStep::Success);
    camera.shoot("wifi-6-success");
    wifi.set_error("Zugriff abgelehnt, bitte Passwort prüfen".into());
    wifi.set_step(WifiStep::Failure);
    camera.shoot("wifi-7-failure");

    let call = app.global::<Call>();
    call.set_name("Anna Berger".into());
    call.set_initials("AB".into());
    call.set_disc(p4m_ui::slint::Color::from_rgb_u8(0x36, 0x8b, 0xd6));
    call.set_volume(60);
    call.set_duration("12:07".into());
    let steps = [
        (CallStep::Incoming, "incoming", "ruft an"),
        (CallStep::Calling, "calling", "Es klingelt …"),
        (CallStep::Connecting, "connecting", "Wird verbunden …"),
        (CallStep::Talking, "talking", ""),
        (
            CallStep::Interrupted,
            "interrupted",
            "Verbindung unterbrochen …",
        ),
        (CallStep::Over, "over", "Gespräch beendet"),
    ];
    for (step, name, state) in steps {
        call.set_step(step);
        call.set_state(state.into());
        camera.shoot(&format!("call-{name}"));
    }
    call.set_step(CallStep::Talking);
    call.set_name("Familie".into());
    call.set_others("Im Gespräch: Anna, Ben, Clara".into());
    call.set_news("Clara ist jetzt dabei".into());
    call.set_muted(true);
    camera.shoot("call-group");
}
