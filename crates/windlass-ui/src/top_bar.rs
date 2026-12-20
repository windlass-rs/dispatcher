//! The top bar every app shares: the product's wordmark, context pills, the
//! search/command field (opens the palette), the pending-approvals pill and
//! a settings button.
//!
//! The bar knows no product: the app passes its name, its pills (and what
//! each opens), the approvals count and the click handlers.
//!
//! ```ignore
//! TopBar::new("capstan")
//!     .integrated(true)
//!     .pill(ContextPill::new("ctx", "kind-demo").chip("PROD").danger(true).on_click(..))
//!     .separator()
//!     .pill(ContextPill::new("ns", "shop").on_click(..))
//!     .on_search(|_, window, cx| /* open the palette */)
//!     .approvals(pending, |_, window, cx| /* focus the oldest card */)
//!     .on_settings(|_, window, cx| /* open settings */)
//! ```
//!
//! With [`TopBar::integrated`], the window has no system title strip
//! ([`ui::integrated_window_options`](crate::ui::integrated_window_options)):
//! the bar leaves room for the traffic lights and moves the window when
//! dragged.

use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, ElementId, InteractiveElement, IntoElement, MouseButton,
    ParentElement as _, RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    chip::kbd,
    theme::{self, TextScale as _},
    ui::{self, IconName, Sizable as _},
};

type OnClick = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A press on a bar control must not start a window move (in an
/// integrated title bar, the bar moves the window on a drag).
fn keep_press<E: InteractiveElement>(el: E) -> E {
    el.on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
}

/// The words in the search field.
pub const SEARCH_PLACEHOLDER: &str = "Search or run a command";

/// The pending-approvals pill's words: `1 approval`, `3 approvals`.
pub fn approvals_label(pending: usize) -> String {
    if pending == 1 {
        "1 approval".to_owned()
    } else {
        format!("{pending} approvals")
    }
}

/// The wordmark: the product's lowercase name and an accent period.
pub fn wordmark(name: impl Into<SharedString>) -> impl IntoElement {
    let name: SharedString = name.into();
    ui::h_flex()
        .flex_none()
        .text_emphasis()
        .font_weight(theme::WEIGHT_SEMIBOLD)
        .text_color(theme::TEXT)
        .child(name.to_lowercase())
        .child(div().text_color(theme::ACCENT).child("."))
}

/// A context switcher in the bar: a mono label, an optional chip (`PROD`),
/// a chevron. Its click opens what the app passes (a picker, a menu).
#[derive(IntoElement)]
pub struct ContextPill {
    id: ElementId,
    label: SharedString,
    chip: Option<SharedString>,
    danger: bool,
    tooltip: Option<SharedString>,
    on_click: Option<OnClick>,
}

impl ContextPill {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            chip: None,
            danger: false,
            tooltip: None,
            on_click: None,
        }
    }

    /// A chip after the label (`PROD`, `READ-ONLY`).
    #[must_use]
    pub fn chip(mut self, chip: impl Into<SharedString>) -> Self {
        self.chip = Some(chip.into());
        self
    }

    /// The danger-soft variant (a production context): the pill in soft
    /// red, its chip in solid red.
    #[must_use]
    pub fn danger(mut self, danger: bool) -> Self {
        self.danger = danger;
        self
    }

    /// A tooltip (the full name or server, say).
    #[must_use]
    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    /// What a click opens.
    #[must_use]
    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl std::fmt::Debug for ContextPill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContextPill")
            .field("label", &self.label)
            .field("chip", &self.chip)
            .field("danger", &self.danger)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for ContextPill {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let danger = self.danger;
        let tooltip = self.tooltip;
        ui::h_flex()
            .id(self.id)
            .flex_none()
            .h(theme::CONTROL_H)
            .px(theme::SPACE_10)
            .gap(theme::SPACE_8)
            .rounded(theme::RADIUS)
            .border_1()
            .map(|el| {
                if danger {
                    el.bg(theme::DANGER_SOFT_BG)
                        .border_color(theme::DANGER_SOFT_BORDER)
                        .hover(|s| s.border_color(theme::DANGER))
                } else {
                    el.border_color(theme::BORDER)
                        .hover(|s| s.bg(theme::HOVER).border_color(theme::BORDER_STRONG))
                }
            })
            .text_color(theme::TEXT)
            .cursor_pointer()
            .child(
                div()
                    .text_mono()
                    .max_w(px(220.))
                    .truncate()
                    .child(self.label),
            )
            .when_some(self.chip, |el, chip| {
                el.child(
                    div()
                        .px(px(5.))
                        .rounded(px(4.))
                        .font_family(theme::MONO_FONT_FAMILY)
                        .text_size(px(10.5))
                        .font_weight(theme::WEIGHT_MEDIUM)
                        .map(|c| {
                            if danger {
                                c.bg(theme::DANGER).text_color(theme::ACCENT_FG)
                            } else {
                                c.bg(theme::RAISED).text_color(theme::TEXT_2)
                            }
                        })
                        .child(chip),
                )
            })
            .child(
                ui::Icon::new(IconName::ChevronDown)
                    .xsmall()
                    .text_color(theme::TEXT_2),
            )
            .when_some(self.on_click, |el, f| {
                keep_press(el).on_click(move |e, w, cx| f(e, w, cx))
            })
            .when_some(tooltip, |el, tip| {
                el.tooltip(move |window, cx| ui::text_tooltip(tip.clone(), window, cx))
            })
    }
}

/// The product's top bar (see the module docs).
#[derive(IntoElement)]
pub struct TopBar {
    name: SharedString,
    integrated: bool,
    start: Vec<AnyElement>,
    end: Vec<AnyElement>,
    search_label: SharedString,
    search_keys: SharedString,
    on_search: Option<OnClick>,
    approvals: usize,
    on_approvals: Option<OnClick>,
    on_settings: Option<OnClick>,
}

impl TopBar {
    /// A bar for `name` (drawn lowercase, with the accent period).
    pub fn new(name: impl Into<SharedString>) -> Self {
        Self {
            name: name.into(),
            integrated: false,
            start: Vec::new(),
            end: Vec::new(),
            search_label: SEARCH_PLACEHOLDER.into(),
            search_keys: "⌘K".into(),
            on_search: None,
            approvals: 0,
            on_approvals: None,
            on_settings: None,
        }
    }

    /// The window has an integrated title bar: leave room for the traffic
    /// lights and move the window when the bar is dragged.
    #[must_use]
    pub fn integrated(mut self, integrated: bool) -> Self {
        self.integrated = integrated;
        self
    }

    /// A context pill after the wordmark.
    #[must_use]
    pub fn pill(mut self, pill: ContextPill) -> Self {
        self.start.push(pill.into_any_element());
        self
    }

    /// A `/` between two pills (a context and what's inside it).
    #[must_use]
    pub fn separator(mut self) -> Self {
        self.start.push(
            div()
                .flex_none()
                .text_color(theme::BORDER_STRONG)
                .child("/")
                .into_any_element(),
        );
        self
    }

    /// Anything else after the pills (a status word, a toggle).
    #[must_use]
    pub fn start_child(mut self, child: impl IntoElement) -> Self {
        self.start.push(child.into_any_element());
        self
    }

    /// Anything before the search field (a refresh button, say).
    #[must_use]
    pub fn end_child(mut self, child: impl IntoElement) -> Self {
        self.end.push(child.into_any_element());
        self
    }

    /// The search field's words ([`SEARCH_PLACEHOLDER`] by default).
    #[must_use]
    pub fn search_label(mut self, label: impl Into<SharedString>) -> Self {
        self.search_label = label.into();
        self
    }

    /// The search field's key hint (`⌘K` by default).
    #[must_use]
    pub fn search_keys(mut self, keys: impl Into<SharedString>) -> Self {
        self.search_keys = keys.into();
        self
    }

    /// What clicking the search field does (open the palette).
    #[must_use]
    pub fn on_search(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_search = Some(Rc::new(f));
        self
    }

    /// The pending approvals: the pill shows when `pending > 0`; a click
    /// usually focuses the oldest card.
    #[must_use]
    pub fn approvals(
        mut self,
        pending: usize,
        f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.approvals = pending;
        self.on_approvals = Some(Rc::new(f));
        self
    }

    /// The settings button; without it, none is drawn.
    #[must_use]
    pub fn on_settings(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_settings = Some(Rc::new(f));
        self
    }
}

impl std::fmt::Debug for TopBar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TopBar")
            .field("name", &self.name)
            .field("integrated", &self.integrated)
            .field("approvals", &self.approvals)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for TopBar {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let search = ui::h_flex()
            .id("top-bar-search")
            .flex_none()
            .w(px(300.))
            .h(theme::CONTROL_H)
            .px(theme::SPACE_10)
            .gap(theme::SPACE_8)
            .rounded(theme::RADIUS)
            .border_1()
            .border_color(theme::BORDER)
            .bg(theme::SURFACE)
            .text_color(theme::TEXT_3)
            .cursor_pointer()
            .hover(|s| s.border_color(theme::BORDER_STRONG))
            .child(ui::Icon::new(IconName::Search).small())
            .child(div().flex_1().truncate().child(self.search_label))
            .child(kbd(self.search_keys))
            .when_some(self.on_search, |el, f| {
                keep_press(el).on_click(move |e, w, cx| f(e, w, cx))
            });
        let approvals = (self.approvals > 0).then(|| {
            let pill = ui::h_flex()
                .id("top-bar-approvals")
                .flex_none()
                .h(theme::CONTROL_H)
                .px(theme::SPACE_10)
                .gap(theme::SPACE_6)
                .rounded(theme::RADIUS)
                .border_1()
                .border_color(theme::ACCENT_SOFT_BORDER)
                .bg(theme::ACCENT_SOFT_BG)
                .text_color(theme::ACCENT)
                .font_weight(theme::WEIGHT_MEDIUM)
                .cursor_pointer()
                .hover(|s| s.border_color(theme::ACCENT))
                .child(div().size(px(7.)).rounded_full().bg(theme::ACCENT))
                .child(approvals_label(self.approvals));
            match self.on_approvals {
                Some(f) => keep_press(pill).on_click(move |e, w, cx| f(e, w, cx)),
                None => pill,
            }
        });
        let settings = self.on_settings.map(|f| {
            keep_press(
                ui::h_flex()
                    .id("top-bar-settings")
                    .flex_none()
                    .size(theme::CONTROL_H)
                    .justify_center()
                    .rounded(theme::RADIUS)
                    .border_1()
                    .border_color(theme::BORDER)
                    .text_color(theme::TEXT_2)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::HOVER).text_color(theme::TEXT))
                    .child(ui::Icon::new(IconName::Settings).small()),
            )
            .tooltip(|window, cx| ui::text_tooltip("Settings".into(), window, cx))
            .on_click(move |e, w, cx| f(e, w, cx))
        });
        let row = ui::h_flex()
            .size_full()
            .gap(theme::SPACE_12)
            .text_body()
            .child(div().mr(theme::SPACE_8).child(wordmark(self.name)))
            .children(self.start)
            .child(div().flex_1())
            .children(self.end)
            .child(search)
            .children(approvals)
            .children(settings);
        if self.integrated {
            ui::drag_region(row.into_any_element(), theme::TOP_BAR_H, theme::SPACE_16)
        } else {
            ui::h_flex()
                .flex_none()
                .w_full()
                .h(theme::TOP_BAR_H)
                .px(theme::SPACE_16)
                .border_b_1()
                .border_color(theme::HAIRLINE)
                .bg(theme::BG)
                .child(row)
                .into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approvals_label_counts() {
        assert_eq!(approvals_label(1), "1 approval");
        assert_eq!(approvals_label(3), "3 approvals");
    }
}
