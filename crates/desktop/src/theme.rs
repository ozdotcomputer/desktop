//! The Oz brand book, Quiet volume: Ink and Lavender carry the window, and a
//! color only appears when it means something. Colors are `0xRRGGBB`.
//!
//! Violet is Oz or the one main action, teal is done or ready, amber is still
//! in progress, pink is an error or needs attention. Lilac (and Grey, on
//! Lavender) is secondary text. The app is dark (Ink) only.

use std::borrow::Cow;

use gpui::App;

pub const INK: u32 = 0x150d18;
pub const LAVENDER: u32 = 0xf5ebf9;
pub const VIOLET: u32 = 0xb451db;
pub const TEAL: u32 = 0x2eb8bc;
pub const AMBER: u32 = 0xffb771;
pub const PINK: u32 = 0xf180a3;
pub const LILAC: u32 = 0xcdc0d3;

// Steps between Ink and Lavender, as in tokens.css.
/// Ink 92%, Lavender 8%: cards, fields, hovered rows.
pub const INK_RAISED: u32 = 0x271f2a;
/// Ink 80%, Lavender 20%: hairlines and meter tracks.
pub const INK_LINE: u32 = 0x423945;
/// Lavender 88%, Ink 12%: body text.
pub const TEXT: u32 = 0xdad0de;
/// Lilac 80%, Ink 20%: text that is still settling, such as draft lines.
pub const LILAC_DIM: u32 = 0xa89cae;

/// Display and headings.
pub const DISPLAY: &str = "Bricolage Grotesque";
/// Everything else in the UI.
pub const UI: &str = "Gabarito";
/// Times and numbers.
pub const MONO: &str = "JetBrains Mono";

/// The bundled brand fonts. All three are SIL OFL 1.1; the licenses sit next
/// to the files in `assets/fonts/licenses`.
const FONTS: [&[u8]; 7] = [
    include_bytes!("../assets/fonts/BricolageGrotesque-SemiBold.ttf"),
    include_bytes!("../assets/fonts/BricolageGrotesque-Bold.ttf"),
    include_bytes!("../assets/fonts/Gabarito-Regular.ttf"),
    include_bytes!("../assets/fonts/Gabarito-Medium.ttf"),
    include_bytes!("../assets/fonts/Gabarito-SemiBold.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Medium.ttf"),
];

/// Registers the brand fonts with GPUI's text system. Without them text falls
/// back to whatever the platform resolves, so a failure is logged, not fatal.
pub fn load_fonts(cx: &App) {
    let fonts = FONTS.iter().map(|f| Cow::Borrowed(*f)).collect();
    if let Err(e) = cx.text_system().add_fonts(fonts) {
        log::error!("brand fonts not loaded: {e:#}");
    }
}
