//! The Windlass look: the color tokens, the two typefaces and the size
//! scale every app draws with.
//!
//! [`ui::init`](crate::ui::init) registers the fonts and applies these tokens
//! to the widget library's theme, so widgets (buttons, inputs, lists,
//! dialogs) already wear them. Views draw their own elements with the same
//! names: `.bg(theme::RAISED)`, `.text_color(theme::TEXT_3)`,
//! `.h(theme::ROW_H)`, `.text_caption()`.
//!
//! The rules the tokens encode:
//! - [`ACCENT`] is the only accent: primary buttons, the focus ring, the
//!   active tab's underline, selection, the daemon lamp. Warnings use it too.
//! - [`DANGER`] marks production, destructive steps, errors and diff
//!   removals; [`SUCCESS`] marks healthy states and diff additions. No other
//!   hue appears.
//! - Hairlines, not boxes: panes are split by [`HAIRLINE`], rows by
//!   [`HAIRLINE_SOFT`]; [`BORDER`] outlines controls.
//! - Text comes in three steps: [`TEXT`], [`TEXT_2`] (secondary) and
//!   [`TEXT_3`] (labels, placeholders, mono captions).
//! - Mono is for identifiers, paths, numbers, code, key caps and uppercase
//!   section labels. Sentences are Geist: 13 px body, or 12 px
//!   [`TextScale::text_note`] for a hint, a description or a detail line,
//!   never a mono caption.
//! - A window's text is 13 px unless a view says otherwise:
//!   [`ui::root`](crate::ui::root) sets [`TEXT_BODY`], and the widgets
//!   (inputs, selects, checkboxes, switches, buttons) draw at the same
//!   size (13.1 px: the widget library's `text_sm` on the 15 px [`REM`]).
//!   Its controls are 30 px tall, between [`CONTROL_H_SM`] and
//!   [`CONTROL_H`]; `.small()` ones are 22.5 px, for dense rows only.

use std::borrow::Cow;

use gpui::{App, Background, Fill, FontWeight, Hsla, Pixels, Rgba, Styled, px, rgb, rgba};

/// A token color, `0xRRGGBB`. Converts into whatever a style method takes
/// (`Hsla`, `Rgba`, `Fill`, `Background`), so `.bg(theme::BG)` and
/// `.text_color(theme::TEXT)` work as they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Hex(pub u32);

impl Hex {
    /// The color, opaque.
    pub fn hsla(self) -> Hsla {
        rgb(self.0).into()
    }

    /// The color at `opacity` (0.0 to 1.0): tints and overlays.
    pub fn alpha(self, opacity: f32) -> Hsla {
        let a = (opacity.clamp(0., 1.) * 255.).round() as u32;
        rgba(self.0 << 8 | a).into()
    }

    /// `#RRGGBB`, as theme files spell it.
    pub fn css(self) -> String {
        format!("#{:06X}", self.0)
    }
}

impl From<Hex> for Hsla {
    fn from(hex: Hex) -> Self {
        hex.hsla()
    }
}

impl From<Hex> for Rgba {
    fn from(hex: Hex) -> Self {
        rgb(hex.0)
    }
}

impl From<Hex> for Fill {
    fn from(hex: Hex) -> Self {
        hex.hsla().into()
    }
}

impl From<Hex> for Background {
    fn from(hex: Hex) -> Self {
        hex.hsla().into()
    }
}

// --- Surfaces -------------------------------------------------------------

/// The window's ground.
pub const BG: Hex = Hex(0x0A0B0D);
/// Inputs, cards, popovers.
pub const SURFACE: Hex = Hex(0x111316);
/// The selected row, the active nav item, a strong hover.
pub const RAISED: Hex = Hex(0x16181C);
/// A row's or nav item's hover.
pub const HOVER: Hex = Hex(0x121418);

// --- Lines ----------------------------------------------------------------

/// Pane dividers and the table header's rule.
pub const HAIRLINE: Hex = Hex(0x1E2126);
/// Separators between rows.
pub const HAIRLINE_SOFT: Hex = Hex(0x16181C);
/// Control borders (inputs, selects, outline buttons).
pub const BORDER: Hex = Hex(0x22252B);
/// Secondary buttons and key caps.
pub const BORDER_STRONG: Hex = Hex(0x2E323A);

// --- Text -----------------------------------------------------------------

/// Primary text.
pub const TEXT: Hex = Hex(0xEDEEF0);
/// Secondary text.
pub const TEXT_2: Hex = Hex(0xA3A7AE);
/// Labels, placeholders, mono captions (4.5:1 on [`BG`]).
pub const TEXT_3: Hex = Hex(0x7C818A);

// --- Accent and states ------------------------------------------------------

/// Signal yellow, the only accent.
pub const ACCENT: Hex = Hex(0xF2B705);
/// Text on [`ACCENT`].
pub const ACCENT_FG: Hex = Hex(0x0A0B0D);
/// A soft accent fill (the pending-approvals pill).
pub const ACCENT_SOFT_BG: Hex = Hex(0x1F1A08);
/// The soft accent fill's border.
pub const ACCENT_SOFT_BORDER: Hex = Hex(0x5A4810);

/// Production, destructive steps, errors, diff removals.
pub const DANGER: Hex = Hex(0xF2615A);
/// A soft danger fill (a PROD chip, an error banner).
pub const DANGER_SOFT_BG: Hex = Hex(0x2A1416);
/// The soft danger fill's border.
pub const DANGER_SOFT_BORDER: Hex = Hex(0x5C2A2C);
/// Text on the soft danger fill.
pub const DANGER_SOFT_TEXT: Hex = Hex(0xF4A09B);

/// Healthy states, diff additions.
pub const SUCCESS: Hex = Hex(0x3FB97A);
/// A soft success fill.
pub const SUCCESS_SOFT_BG: Hex = Hex(0x0F2219);
/// The soft success fill's border.
pub const SUCCESS_SOFT_BORDER: Hex = Hex(0x1D4A33);
/// Text on the soft success fill.
pub const SUCCESS_SOFT_TEXT: Hex = Hex(0x8FDDB2);

// --- Code -------------------------------------------------------------------

/// Keys, names and other code identifiers.
pub const SYNTAX_KEY: Hex = TEXT;
/// String literals.
pub const SYNTAX_STRING: Hex = Hex(0xE8C468);
/// Punctuation and plain code text.
pub const SYNTAX_PLAIN: Hex = TEXT_2;
/// Comments.
pub const SYNTAX_COMMENT: Hex = TEXT_3;

// --- Type -------------------------------------------------------------------

/// The UI typeface (bundled, SIL OFL 1.1).
pub const FONT_FAMILY: &str = "Geist";
/// Identifiers, paths, numbers, captions and code (bundled, SIL OFL 1.1).
pub const MONO_FONT_FAMILY: &str = "Geist Mono";

/// The window's rem: 15 px, so the widget library's own steps land on the
/// type scale: `text_xs` is the 11 px caption, `text_sm` the 13 px body (and
/// the widgets' text), `text_base` the 15 px emphasis, `text_lg` the 17 px
/// title, `text_2xl` the 22 px page title; `h_8` is a 30 px control.
pub const REM: Pixels = px(15.);

/// 11 px: captions and mono labels (section labels are uppercase).
pub const TEXT_CAPTION: Pixels = px(11.);
/// 12 px: mono body (identifiers, values, code).
pub const TEXT_MONO: Pixels = px(12.);
/// 12 px: a sentence beside or under something (a hint, a row's
/// description, a note, an empty state's detail), in Geist.
pub const TEXT_NOTE: Pixels = px(12.);
/// 13 px: UI body, the widgets' text size.
pub const TEXT_BODY: Pixels = px(13.);
/// 15 px: emphasis.
pub const TEXT_EMPHASIS: Pixels = px(15.);
/// 17 px: an inspector's title.
pub const TEXT_TITLE: Pixels = px(17.);
/// 22 px: a page title (weight 500).
pub const TEXT_PAGE_TITLE: Pixels = px(22.);

/// Body text.
pub const WEIGHT_REGULAR: FontWeight = FontWeight::NORMAL;
/// Titles, active items, labels that need a little weight.
pub const WEIGHT_MEDIUM: FontWeight = FontWeight::MEDIUM;
/// The strongest weight in use; no bold walls.
pub const WEIGHT_SEMIBOLD: FontWeight = FontWeight::SEMIBOLD;

// --- Space and shape --------------------------------------------------------

/// Spacing scale, in px: gaps and paddings take one of these.
pub const SPACE_4: Pixels = px(4.);
pub const SPACE_6: Pixels = px(6.);
pub const SPACE_8: Pixels = px(8.);
pub const SPACE_10: Pixels = px(10.);
pub const SPACE_12: Pixels = px(12.);
pub const SPACE_16: Pixels = px(16.);
pub const SPACE_20: Pixels = px(20.);
pub const SPACE_24: Pixels = px(24.);

/// Nav items and small chips.
pub const RADIUS_SM: Pixels = px(6.);
/// Controls: buttons, inputs, selects (the widgets' default radius).
pub const RADIUS: Pixels = px(8.);
/// Cards, dialogs, approval cards.
pub const RADIUS_LG: Pixels = px(12.);

/// A compact control (toolbar buttons, small inputs).
pub const CONTROL_H_SM: Pixels = px(28.);
/// A regular control.
pub const CONTROL_H: Pixels = px(32.);
/// A table or list row.
pub const ROW_H: Pixels = px(40.);
/// A table's header row.
pub const HEADER_ROW_H: Pixels = px(34.);
/// The top bar.
pub const TOP_BAR_H: Pixels = px(52.);
/// The status bar.
pub const STATUS_BAR_H: Pixels = px(28.);

/// The type scale on any styled element.
pub trait TextScale: Styled + Sized {
    /// 11 px mono, [`TEXT_3`]: a caption or a mono label (a kind, a count,
    /// an uppercase section label). Not for sentences: see
    /// [`text_note`](Self::text_note).
    fn text_caption(self) -> Self {
        self.font_family(MONO_FONT_FAMILY)
            .text_size(TEXT_CAPTION)
            .text_color(TEXT_3)
    }

    /// 12 px mono: identifiers, paths, numbers, values.
    fn text_mono(self) -> Self {
        self.font_family(MONO_FONT_FAMILY).text_size(TEXT_MONO)
    }

    /// 12 px Geist, [`TEXT_3`]: a sentence of secondary prose (a hint, a
    /// description, a note, a detail line). Sets the family, so it reads as
    /// sans inside a mono container too.
    fn text_note(self) -> Self {
        self.font_family(FONT_FAMILY)
            .text_size(TEXT_NOTE)
            .text_color(TEXT_3)
    }

    /// 13 px: UI body.
    fn text_body(self) -> Self {
        self.text_size(TEXT_BODY)
    }

    /// 15 px medium: emphasis.
    fn text_emphasis(self) -> Self {
        self.text_size(TEXT_EMPHASIS).font_weight(WEIGHT_MEDIUM)
    }

    /// 17 px medium: an inspector's title.
    fn text_title(self) -> Self {
        self.text_size(TEXT_TITLE).font_weight(WEIGHT_MEDIUM)
    }

    /// 22 px medium: a page title.
    fn text_page_title(self) -> Self {
        self.text_size(TEXT_PAGE_TITLE).font_weight(WEIGHT_MEDIUM)
    }
}

impl<E: Styled> TextScale for E {}

/// The bundled font files: Geist and Geist Mono at 400, 500, 600 and 700.
const FONTS: [&[u8]; 8] = [
    include_bytes!("../fonts/Geist-Regular.ttf"),
    include_bytes!("../fonts/Geist-Medium.ttf"),
    include_bytes!("../fonts/Geist-SemiBold.ttf"),
    include_bytes!("../fonts/Geist-Bold.ttf"),
    include_bytes!("../fonts/GeistMono-Regular.ttf"),
    include_bytes!("../fonts/GeistMono-Medium.ttf"),
    include_bytes!("../fonts/GeistMono-SemiBold.ttf"),
    include_bytes!("../fonts/GeistMono-Bold.ttf"),
];

/// Registers [`FONT_FAMILY`] and [`MONO_FONT_FAMILY`] with GPUI's text
/// system. `false` when the platform refused them: the theme then keeps the
/// system fonts.
pub(crate) fn register_fonts(cx: &App) -> bool {
    cx.text_system()
        .add_fonts(FONTS.iter().map(|font| Cow::Borrowed(*font)).collect())
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alpha_keeps_the_hue() {
        let tint = ACCENT.alpha(0.5);
        let solid = ACCENT.hsla();
        assert!((tint.h - solid.h).abs() < 1e-3);
        assert!((tint.a - 0.5).abs() < 0.01);
        assert_eq!(ACCENT.css(), "#F2B705");
    }
}
