//! Renders every screen to a PNG with made-up content:
//! `cargo run -p p4m-sim -- <directory>`.

use std::path::Path;

use p4m_sim::Sim;
use p4m_ui::slint::{ComponentHandle, ModelRc, VecModel};
use p4m_ui::{Network, Wifi, WifiStep};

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
}
