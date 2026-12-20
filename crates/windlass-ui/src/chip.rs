//! Chips and badges: small marks next to a name or in a cell.
//!
//! - [`prod_chip`]: the production mark, solid danger red, in every app.
//! - [`tag`]: a neutral label (a label, a kind, a flag).
//! - [`state_chip`]: a state with its dot, on the soft fill of its
//!   [`Tone`] ("2/2 ready", "Failed", "Pending").
//! - [`count`]: a mono count ([`TEXT_3`](theme::TEXT_3), or the accent
//!   when it asks for attention).
//! - [`kbd`]: a key hint (`⌘K`); [`kbd_on_accent`] on an accent button.
//! - [`status_dot`]: the 7 px dot alone (tables, lists, the status bar).
//!
//! Each returns a `Div`, so a caller can still add an id, a tooltip or a
//! margin.

use gpui::{Div, FontWeight, Hsla, ParentElement as _, SharedString, Styled as _, div, px};

use crate::theme::{self, Hex, TextScale as _};

/// What a state means, and so its color. There is no other hue: anything
/// that needs attention but is not an error wears the accent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tone {
    /// Unknown, idle, finished: gray.
    #[default]
    Neutral,
    /// Pending, waiting, needs attention: the accent.
    Accent,
    /// Healthy, running, done well.
    Success,
    /// Failed, production, destructive.
    Danger,
}

impl Tone {
    /// The solid color: dots, the text of a mark.
    pub fn solid(self) -> Hex {
        match self {
            Tone::Neutral => theme::TEXT_3,
            Tone::Accent => theme::ACCENT,
            Tone::Success => theme::SUCCESS,
            Tone::Danger => theme::DANGER,
        }
    }

    /// The soft fill, its border and the text on it.
    pub fn soft(self) -> (Hex, Hex, Hex) {
        match self {
            Tone::Neutral => (theme::SURFACE, theme::BORDER_STRONG, theme::TEXT_2),
            Tone::Accent => (
                theme::ACCENT_SOFT_BG,
                theme::ACCENT_SOFT_BORDER,
                theme::ACCENT,
            ),
            Tone::Success => (
                theme::SUCCESS_SOFT_BG,
                theme::SUCCESS_SOFT_BORDER,
                theme::SUCCESS_SOFT_TEXT,
            ),
            Tone::Danger => (
                theme::DANGER_SOFT_BG,
                theme::DANGER_SOFT_BORDER,
                theme::DANGER_SOFT_TEXT,
            ),
        }
    }
}

/// A 7 px dot in the tone's color.
pub fn status_dot(tone: Tone) -> Div {
    dot(tone.solid().hsla(), px(7.))
}

/// A round dot of any color and size (the daemon lamp, legends).
pub fn dot(color: impl Into<Hsla>, size: gpui::Pixels) -> Div {
    div().flex_none().size(size).rounded_full().bg(color.into())
}

/// The production mark: `PROD` in mono on solid danger red. Always red,
/// in every app.
pub fn prod_chip() -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(theme::DANGER)
        .text_color(theme::ACCENT_FG)
        .font_family(theme::MONO_FONT_FAMILY)
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .child("PROD")
}

/// A neutral tag: mono text in a thin border.
pub fn tag(text: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(4.))
        .border_1()
        .border_color(theme::BORDER_STRONG)
        .text_color(theme::TEXT_2)
        .font_family(theme::MONO_FONT_FAMILY)
        .text_size(theme::TEXT_CAPTION)
        .whitespace_nowrap()
        .child(text.into())
}

/// A state: a dot and a short text on the tone's soft fill, as a pill.
pub fn state_chip(tone: Tone, text: impl Into<SharedString>) -> Div {
    let (bg, border, fg) = tone.soft();
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .px(theme::SPACE_8)
        .py(px(1.))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_color(fg)
        .text_size(theme::TEXT_CAPTION)
        .whitespace_nowrap()
        .child(dot(tone.solid().hsla(), px(6.)))
        .child(text.into())
}

/// A count in mono: [`TEXT_3`](theme::TEXT_3), or the accent when
/// `attention` (pending items, a forward running).
pub fn count(text: impl Into<SharedString>, attention: bool) -> Div {
    div()
        .flex_none()
        .text_caption()
        .text_color(if attention {
            theme::ACCENT
        } else {
            theme::TEXT_3
        })
        .child(text.into())
}

/// A key hint (`⌘K`): mono caption in a key cap.
pub fn kbd(keys: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .py(px(1.))
        .rounded(px(4.))
        .border_1()
        .border_color(theme::BORDER_STRONG)
        .text_caption()
        .whitespace_nowrap()
        .child(keys.into())
}

/// [`kbd`] on an accent button (Allow once): darker, on the accent.
pub fn kbd_on_accent(keys: impl Into<SharedString>) -> Div {
    kbd(keys)
        .border_color(theme::ACCENT_FG.alpha(0.35))
        .text_color(theme::ACCENT_FG.alpha(0.7))
}
