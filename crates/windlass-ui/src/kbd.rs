//! A key cap (`⌘K`, `⌘↵`) for hints next to commands and buttons.
//!
//! Minimal on purpose: the shared widget set may grow a richer one (with
//! bindings looked up from actions); this one draws a label.

use gpui::{Div, ParentElement as _, SharedString, Styled as _, px};

use crate::{
    theme::{self, TextScale as _},
    ui,
};

/// `label` in a hairline key cap: mono caption, strong border.
pub fn kbd(label: impl Into<SharedString>) -> Div {
    ui::h_flex()
        .flex_none()
        .h(px(18.))
        .px(px(5.))
        .rounded(px(4.))
        .border_1()
        .border_color(theme::BORDER_STRONG)
        .text_caption()
        .line_height(px(16.))
        .child(label.into())
}

/// `label` as a key cap on an accent button (darker, on the accent).
pub fn kbd_on_accent(label: impl Into<SharedString>) -> Div {
    kbd(label)
        .border_color(theme::ACCENT_FG.alpha(0.35))
        .text_color(theme::ACCENT_FG.alpha(0.7))
}
