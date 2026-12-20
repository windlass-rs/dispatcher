//! Status-bar pieces: the bar itself, the lamp that says where actions run
//! and the pending-approvals badge.

use gpui::{
    App, ClickEvent, Div, InteractiveElement as _, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::{
    theme::{self, TextScale as _},
    ui::{self, IconName, Sizable as _},
};

/// Where actions run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendMode {
    /// In the per-user daemon, over its socket.
    Daemon,
    /// In this process, through an embedded host.
    Embedded,
}

impl BackendMode {
    pub fn label(self) -> &'static str {
        match self {
            BackendMode::Daemon => "daemon",
            BackendMode::Embedded => "embedded",
        }
    }
}

/// The bar along the window's bottom edge (mono captions on the ground,
/// under a hairline); add its pieces as children.
pub fn bar(_cx: &App) -> Div {
    ui::h_flex()
        .h(theme::STATUS_BAR_H)
        .px(theme::SPACE_12)
        .gap(theme::SPACE_12)
        .flex_none()
        .border_t_1()
        .border_color(theme::HAIRLINE)
        .bg(theme::BG)
        .text_caption()
}

/// A small colored dot, the status bar's lamp.
pub fn lamp(color: gpui::Hsla) -> Div {
    div().size(px(6.)).rounded_full().bg(color)
}

/// `● daemon` / `● embedded`, with `note` (how the backend was chosen) as
/// its tooltip. The daemon's lamp is the accent; an embedded backend's is
/// dim.
pub fn backend_indicator(mode: BackendMode, note: SharedString, _cx: &App) -> Stateful<Div> {
    ui::h_flex()
        .id("backend-mode")
        .gap(theme::SPACE_6)
        .child(lamp(match mode {
            BackendMode::Daemon => theme::ACCENT.hsla(),
            BackendMode::Embedded => theme::TEXT_3.hsla(),
        }))
        .child(mode.label())
        .tooltip(move |window, cx| ui::text_tooltip(note.clone(), window, cx))
}

/// A bell and `2 approvals` in a soft accent pill, when any are pending;
/// `on_click` usually focuses the oldest card.
pub fn approvals_badge(
    pending: usize,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    _cx: &App,
) -> Option<Stateful<Div>> {
    (pending > 0).then(|| {
        ui::h_flex()
            .id("approvals-badge")
            .gap(theme::SPACE_4)
            .px(theme::SPACE_6)
            .rounded_full()
            .border_1()
            .border_color(theme::ACCENT_SOFT_BORDER)
            .bg(theme::ACCENT_SOFT_BG)
            .text_color(theme::ACCENT)
            .cursor_pointer()
            .child(ui::Icon::new(IconName::Bell).xsmall())
            .child(if pending == 1 {
                "1 approval".to_owned()
            } else {
                format!("{pending} approvals")
            })
            .on_click(on_click)
    })
}
