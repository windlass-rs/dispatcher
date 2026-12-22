//! The mono caption every pane uses for its section labels (nav groups,
//! table headers, inspector sections, settings sections): 11 px Geist
//! Mono, uppercase, [`TEXT_3`](crate::theme::TEXT_3).
//!
//! A small module of its own so every shell view (tables, nav, settings,
//! approval cards) draws the same label. Sentences don't go in captions:
//! [`note`] draws them in Geist.

use gpui::{Div, ParentElement as _, SharedString, Styled as _, div};

use crate::theme::{self, TextScale as _};

/// `text`, uppercased, as a section label.
pub fn section_label(text: impl Into<SharedString>) -> Div {
    div()
        .text_caption()
        .whitespace_nowrap()
        .child(uppercase(&text.into()))
}

/// `text` uppercased (the label's own text; GPUI has no text transform).
pub fn uppercase(text: &str) -> SharedString {
    text.to_uppercase().into()
}

/// A mono caption in [`TEXT_3`](theme::TEXT_3), as it is (a kind, a count).
pub fn caption(text: impl Into<SharedString>) -> Div {
    div()
        .text_caption()
        .text_color(theme::TEXT_3)
        .whitespace_nowrap()
        .child(text.into())
}

/// A sentence of secondary prose (a hint, a description, a note): 12 px
/// Geist in [`TEXT_3`](theme::TEXT_3), wrapping. Mono captions are for
/// identifiers and numbers, not sentences.
pub fn note(text: impl Into<SharedString>) -> Div {
    div().text_note().child(text.into())
}
