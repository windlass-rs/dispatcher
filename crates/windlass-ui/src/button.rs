//! Plain buttons drawn from the tokens, for the shell's own views (page
//! headers, inspector action rows, empty states). Each returns a
//! clickable `Stateful<Div>`: add `.on_click(..)`, a tooltip, `.w_full()`.
//!
//! - [`primary_button`]: the accent fill, one per view (the action that
//!   moves the page forward).
//! - [`secondary_button`]: a [`BORDER_STRONG`](theme::BORDER_STRONG)
//!   outline.
//! - [`danger_button`]: a danger outline, for destructive steps (they
//!   still ask before acting).
//! - [`ghost_button`]: text only ("Details", "Cancel" next to a primary).
//!
//! Forms and dialogs keep the widget library's `Button` ([`crate::ui`]).

use gpui::{
    Div, ElementId, InteractiveElement as _, ParentElement as _, Pixels, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, div,
};

use crate::theme;

fn base(id: impl Into<ElementId>, label: impl Into<SharedString>, height: Pixels) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(theme::SPACE_6)
        .h(height)
        .px(theme::SPACE_10)
        .rounded(theme::RADIUS)
        .text_size(theme::TEXT_BODY)
        .whitespace_nowrap()
        .cursor_pointer()
        .child(label.into())
}

/// The accent button, 30 px.
pub fn primary_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    base(id, label, gpui::px(30.))
        .px(theme::SPACE_12)
        .bg(theme::ACCENT)
        .text_color(theme::ACCENT_FG)
        .font_weight(theme::WEIGHT_MEDIUM)
        .hover(|s| s.opacity(0.9))
        .active(|s| s.opacity(0.8))
}

/// An outlined button, 28 px.
pub fn secondary_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    base(id, label, theme::CONTROL_H_SM)
        .border_1()
        .border_color(theme::BORDER_STRONG)
        .text_color(theme::TEXT)
        .hover(|s| s.bg(theme::RAISED))
        .active(|s| s.bg(theme::HOVER))
}

/// A destructive step, outlined in danger red, 28 px.
pub fn danger_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    base(id, label, theme::CONTROL_H_SM)
        .border_1()
        .border_color(theme::DANGER_SOFT_BORDER)
        .text_color(theme::DANGER)
        .hover(|s| s.bg(theme::DANGER_SOFT_BG))
        .active(|s| s.bg(theme::DANGER_SOFT_BG))
}

/// Text only, in [`TEXT_2`](theme::TEXT_2), 28 px.
pub fn ghost_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    base(id, label, theme::CONTROL_H_SM)
        .px(theme::SPACE_6)
        .text_color(theme::TEXT_2)
        .hover(|s| s.text_color(theme::TEXT))
}
