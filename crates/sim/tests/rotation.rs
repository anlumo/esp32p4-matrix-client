//! The firmware lets Slint turn the picture and turns the touches itself. Both
//! have to agree on where a point of the picture is on the glass.

use std::rc::Rc;

use p4m_ui::slint::platform::software_renderer::{
    MinimalSoftwareWindow, RenderingRotation, RepaintBufferType, Rgb565Pixel,
};
use p4m_ui::slint::platform::{Platform, WindowAdapter};
use p4m_ui::slint::{ComponentHandle, PhysicalSize, PlatformError};
use p4m_ui::{App, Wifi, WifiStep};

const W: usize = 1280;
const H: usize = 720;

struct Pc(Rc<MinimalSoftwareWindow>);

impl Platform for Pc {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }

    fn duration_since_start(&self) -> core::time::Duration {
        core::time::Duration::ZERO
    }
}

#[test]
fn the_turned_picture_matches_the_touch_mapping() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    window.set_size(PhysicalSize::new(W as u32, H as u32));
    p4m_ui::slint::platform::set_platform(Box::new(Pc(window.clone()))).unwrap();
    let app = App::new().unwrap();
    app.global::<Wifi>().set_step(WifiStep::Password);
    app.show().unwrap();

    let mut draw = |rotation, stride| {
        let mut pixels = vec![Rgb565Pixel(0); W * H];
        window.request_redraw();
        window.draw_if_needed(|renderer| {
            renderer.set_rendering_rotation(rotation);
            renderer.render(&mut pixels, stride);
        });
        pixels
    };
    let picture = draw(RenderingRotation::NoRotation, W);
    let glass = draw(RenderingRotation::Rotate270, H);

    // `to_picture` in src/board/touch.rs: glass (x, y) is picture (1279 - y, x).
    let differing = (0..W * H)
        .filter(|i| {
            let (x, y) = (i % H, i / H);
            glass[*i] != picture[x * W + (W - 1 - y)]
        })
        .count();
    // Slint shifts turned text by up to a pixel, so its edges may differ.
    assert!(differing < W * H / 50, "{differing} pixels differ");
    let colours: std::collections::HashSet<u16> = picture.iter().map(|p| p.0).collect();
    assert!(colours.len() > 10, "the test picture is not empty");
}
