//! The few looks the pill and the windows share.

use rune::{AppSpec, Color};

/// Every surface sits just above pure black (Tailwind's zinc-950).
pub const BACKGROUND: u32 = 0x09090b;

/// A colour as CSS writes it: 0..255 channels and an alpha.
pub fn rgb([r, g, b]: [f32; 3], alpha: f32) -> Color {
    Color::srgb_u8(r.round() as u8, g.round() as u8, b.round() as u8).alpha(alpha)
}

/// One of sayit's two windows: dark, centred, and hidden until something
/// opens it. Closing it only hides it, so its state survives.
pub fn window<S: 'static>(spec: AppSpec<S>) -> rune::App<S> {
    rune::App::new(spec)
        .app_id("dev.khalid.sayit")
        .color_scheme(rune::ColorScheme::Dark)
        .centered()
        .windowless()
}
