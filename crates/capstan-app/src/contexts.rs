//! The context picker: every kubeconfig context with its prod mark (PROD
//! when tagged, PROD? when only its name or server says so, both red), its
//! server, user and tags. Switching is explicit: a click on "Use".

use capstan_core::actions::ContextRow;
use std::path::Path;

use gpui::{
    Context, EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};
use windlass_ui::{
    button::{ghost_button, primary_button},
    chip::{self, Tone},
    settings::short_path,
    theme::{self, TextScale as _},
};

use crate::{
    model::{self, Badge},
    ui,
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

/// A context's prod mark: PROD (tagged) or PROD? (its name or server
/// says so), both red.
pub fn badge(badge: Badge) -> Option<gpui::Div> {
    match badge {
        Badge::None => None,
        Badge::Prod => Some(chip::prod_chip()),
        Badge::LooksProd => Some(chip::state_chip(Tone::Danger, "PROD?")),
    }
}

impl Render for ContextPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let rows: Vec<_> = self
            .rows
            .iter()
            .map(|row| {
                let current = self.current.as_deref() == Some(row.name.as_str());
                let (use_name, tag_name) = (row.name.clone(), row.name.clone());
                let mut details = vec![model::server_label(row), format!("as {}", row.user)];
                if row.current {
                    details.push("kubeconfig's current".to_owned());
                }
                let reason = row.prod_reason.clone().filter(|_| row.prod);
                let tags = row
                    .tags
                    .iter()
                    .filter(|t| {
                        !t.eq_ignore_ascii_case("prod") && !t.eq_ignore_ascii_case("production")
                    })
                    .map(|t| chip::tag(t.clone()));
                ui::h_flex()
                    .id(SharedString::from(format!("context-{}", row.name)))
                    .gap(theme::SPACE_12)
                    .px(theme::SPACE_16)
                    .py(theme::SPACE_10)
                    .border_t_1()
                    .border_color(theme::HAIRLINE_SOFT)
                    .when(current, |el| el.bg(theme::RAISED))
                    .when(!current, |el| el.hover(|s| s.bg(theme::HOVER)))
                    .child(
                        ui::v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(theme::SPACE_4)
                            .child(
                                ui::h_flex()
                                    .gap(theme::SPACE_8)
                                    .child(
                                        div()
                                            .text_mono()
                                            .font_weight(theme::WEIGHT_MEDIUM)
                                            .truncate()
                                            .child(row.name.clone()),
                                    )
                                    .children(badge(Badge::of(row)))
                                    .children(tags),
                            )
                            .child(div().text_caption().truncate().child(details.join(" · ")))
                            .children(reason.map(|r| div().text_caption().truncate().child(r))),
                    )
                    .child(
                        ghost_button(SharedString::from(format!("tag-{}", row.name)), "Tag…")
                            .on_click(cx.listener(move |_, _, window, cx| {
                                ui::close_dialog(window, cx);
                                cx.emit(PickerEvent::Tag(tag_name.clone()));
                            })),
                    )
                    .child(if current {
                        chip::state_chip(Tone::Success, "shown").into_any_element()
                    } else {
                        primary_button(SharedString::from(format!("use-{}", row.name)), "Use")
                            .on_click(cx.listener(move |_, _, window, cx| {
                                ui::close_dialog(window, cx);
                                cx.emit(PickerEvent::Use(use_name.clone()));
                            }))
                            .into_any_element()
                    })
            })
            .collect();
        let from = if self.kubeconfig.is_empty() {
            "no kubeconfig".to_owned()
        } else {
            self.kubeconfig
                .iter()
                .map(|p| short_path(Path::new(p), home.as_deref()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        ui::v_flex()
            .track_focus(&self.focus)
            .text_body()
            .text_color(theme::TEXT)
            .child(
                ui::v_flex()
                    .px(theme::SPACE_16)
                    .pt(theme::SPACE_16)
                    .pb(theme::SPACE_12)
                    .gap(theme::SPACE_4)
                    .child(div().text_title().child("Contexts"))
                    .child(div().text_caption().child(format!(
                        "From {from}. Every call names its context; agents get no default."
                    ))),
            )
            .child(
                div()
                    .id("context-rows")
                    .max_h(px(440.))
                    .overflow_y_scroll()
                    .pb(theme::SPACE_8)
                    .children(rows)
                    .when(self.rows.is_empty(), |el| {
                        el.child(
                            div()
                                .p(theme::SPACE_16)
                                .text_color(theme::TEXT_3)
                                .child("No contexts: is there a kubeconfig?"),
                        )
                    }),
            )
    }
}
