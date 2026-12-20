//! The context picker: every kubeconfig context with its badge (red PROD
//! when tagged, yellow PROD? when only its name or server says so), its
//! server URL, user and tags. Switching is explicit: a click on "Use".

use capstan_core::actions::ContextRow;
use gpui::{
    Context, EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};

use crate::{
    model::{self, Badge},
    ui::{self, ActiveTheme as _, Button, ButtonVariants as _, Sizable as _},
};

/// What the picker asks of the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerEvent {
    /// Show this context (the dialog closed itself).
    Use(String),
    /// Edit this context's tags.
    Tag(String),
}

pub struct ContextPicker {
    pub(crate) rows: Vec<ContextRow>,
    current: Option<String>,
    kubeconfig: Vec<String>,
    focus: FocusHandle,
}

impl EventEmitter<PickerEvent> for ContextPicker {}

impl Focusable for ContextPicker {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ContextPicker {
    pub fn new(
        rows: Vec<ContextRow>,
        current: Option<String>,
        kubeconfig: Vec<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            rows,
            current,
            kubeconfig,
            focus: cx.focus_handle(),
        }
    }
}

/// A context's badge, drawn: red for a tagged prod, yellow for a guessed
/// one.
pub fn badge(badge: Badge, cx: &gpui::App) -> Option<gpui::Div> {
    let theme = cx.theme();
    let label = badge.label()?;
    let (bg, fg) = match badge {
        Badge::Prod => (theme.danger, theme.danger_foreground),
        Badge::LooksProd | Badge::None => (theme.warning, theme.warning_foreground),
    };
    Some(
        div()
            .flex_none()
            .px_1p5()
            .rounded(px(4.))
            .bg(bg)
            .text_color(fg)
            .text_xs()
            .font_weight(gpui::FontWeight::BOLD)
            .child(label),
    )
}

impl Render for ContextPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, accent) = (theme.muted_foreground, theme.border, theme.accent);
        let rows: Vec<_> =
            self.rows
                .iter()
                .map(|row| {
                    let current = self.current.as_deref() == Some(row.name.as_str());
                    let (use_name, tag_name) = (row.name.clone(), row.name.clone());
                    let mut details = vec![model::server_label(row), format!("as {}", row.user)];
                    if !row.tags.is_empty() {
                        details.push(format!("tags: {}", row.tags.join(", ")));
                    }
                    if row.current {
                        details.push("kubeconfig's current".to_owned());
                    }
                    let reason = row.prod_reason.clone().filter(|_| row.prod);
                    ui::h_flex()
                        .id(SharedString::from(format!("context-{}", row.name)))
                        .gap_3()
                        .px_3()
                        .py_2()
                        .border_b_1()
                        .border_color(border)
                        .when(current, |el| el.bg(accent))
                        .child(
                            ui::v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    ui::h_flex()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .truncate()
                                                .child(row.name.clone()),
                                        )
                                        .children(badge(Badge::of(row), cx)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .truncate()
                                        .child(details.join(" · ")),
                                )
                                .children(reason.map(|r| {
                                    div().text_xs().text_color(muted).truncate().child(r)
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("tag-{}", row.name)))
                                .ghost()
                                .xsmall()
                                .label("Tag…")
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    ui::close_dialog(window, cx);
                                    cx.emit(PickerEvent::Tag(tag_name.clone()));
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("use-{}", row.name)))
                                .small()
                                .when(!current, |b| b.primary())
                                .label(if current { "Shown" } else { "Use" })
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    ui::close_dialog(window, cx);
                                    cx.emit(PickerEvent::Use(use_name.clone()));
                                })),
                        )
                })
                .collect();
        ui::v_flex()
            .track_focus(&self.focus)
            .child(
                ui::v_flex()
                    .p_3()
                    .gap_1()
                    .border_b_1()
                    .border_color(border)
                    .child(div().text_lg().child("Contexts"))
                    .child(div().text_xs().text_color(muted).child(format!(
                        "From {}. Every call names its context; agents get no default.",
                        if self.kubeconfig.is_empty() {
                            "no kubeconfig".to_owned()
                        } else {
                            self.kubeconfig.join(", ")
                        }
                    ))),
            )
            .child(
                div()
                    .id("context-rows")
                    .max_h(px(440.))
                    .overflow_y_scroll()
                    .children(rows)
                    .when(self.rows.is_empty(), |el| {
                        el.child(
                            div()
                                .p_3()
                                .text_sm()
                                .text_color(muted)
                                .child("No contexts: is there a kubeconfig?"),
                        )
                    }),
            )
    }
}
