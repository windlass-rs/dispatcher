//! Drawing the window's shell: the top bar (the context pill, red on
//! prod, with the server in its tooltip; the namespace pill; the search
//! field; the approvals pill; settings), the nav of kinds and tools with
//! their counts, a resource list's page, the status bar and the docked
//! approval cards; and the context picker the context pill opens.

use std::time::Duration;

use gpui::{
    AnyElement, AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use windlass_ui::{
    approvals::{self, DockCorner},
    button::primary_button,
    empty::{EmptyState, ErrorState, LoadingState},
    nav::{Nav, NavGroup, NavItem},
    page::PageHeader,
    status,
    theme::{self, TextScale as _},
    top_bar::{ContextPill, TopBar},
};

use super::{CapstanApp, View};
use crate::{
    actions::{
        APP_CONTEXT, CloseInspector, FocusApprovals, OpenCommandPalette, OpenSettings, PickContext,
        PickNamespace, Refresh, ToggleAutoRefresh,
    },
    contexts::{ContextPicker, PickerEvent},
    model::{self, Badge, KINDS},
    ui::{self, IconName, Input, Sizable as _},
};

/// The nav's width, as in the reference layout.
const NAV_WIDTH: gpui::Pixels = px(232.);
/// The inspector's starting width.
pub(crate) const INSPECTOR_WIDTH: gpui::Pixels = px(500.);

/// The nav's groups: (title, kinds by `Kind::kind`).
const GROUPS: &[(&str, &[&str])] = &[
    ("Workloads", &["Pod", "Deployment", "StatefulSet", "Job"]),
    ("Network", &["Service", "Ingress"]),
    ("Config", &["ConfigMap", "Secret"]),
    ("Cluster", &["Node", "Event"]),
];

/// The nav item of the apply page and of the forwards page.
const NAV_APPLY: &str = "tool-apply";
const NAV_FORWARDS: &str = "tool-forwards";

/// A kind's icon (the nav, empty lists).
pub(crate) fn kind_icon(kind: &str) -> IconName {
    match kind {
        "Pod" => IconName::Frame,
        "Deployment" => IconName::LayoutDashboard,
        "StatefulSet" => IconName::HardDrive,
        "Job" => IconName::Play,
        "Service" => IconName::Network,
        "Ingress" => IconName::Globe,
        "ConfigMap" => IconName::FileText,
        "Secret" => IconName::EyeOff,
        "Node" => IconName::Cpu,
        "Event" => IconName::Bell,
        _ => IconName::Inbox,
    }
}

/// "just now", "12s ago", "3m ago".
pub(crate) fn ago(elapsed: Duration) -> String {
    match elapsed.as_secs() {
        0..=1 => "just now".to_owned(),
        s @ 2..=59 => format!("{s}s ago"),
        s @ 60..=3599 => format!("{}m ago", s / 60),
        s => format!("{}h ago", s / 3600),
    }
}

impl CapstanApp {
    /// Opens the context picker.
    pub(crate) fn pick_context(
        &mut self,
        _: &PickContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Re-read them meanwhile: tags may have changed elsewhere.
        self.load_contexts(cx);
        let rows = self
            .list
            .as_ref()
            .map(|l| l.contexts.clone())
            .unwrap_or_default();
        let kubeconfig = self
            .list
            .as_ref()
            .map(|l| l.kubeconfig.clone())
            .unwrap_or_default();
        let current = self.context.clone();
        let picker = cx.new(|cx| ContextPicker::new(rows, current, kubeconfig, cx));
        cx.subscribe_in(
            &picker,
            window,
            |this, _, event: &PickerEvent, window, cx| match event {
                PickerEvent::Use(context) => this.switch_context(context.clone(), window, cx),
                PickerEvent::Tag(context) => this.tag_context(context.clone(), window, cx),
            },
        )
        .detach();
        let focus = gpui::Focusable::focus_handle(picker.read(cx), cx);
        ui::open_view_dialog_sized(picker.into(), focus, px(640.), window, cx);
    }

    /// "kind-dev / shop", "kind-dev / all namespaces", "kind-dev" (a
    /// cluster-scoped kind).
    pub(crate) fn place(&self, namespaced: bool) -> String {
        let context = self.context.as_deref().unwrap_or("no context");
        match (&self.namespace, namespaced) {
            (_, false) => context.to_owned(),
            (Some(ns), true) => format!("{context} / {ns}"),
            (None, true) => format!("{context} / all namespaces"),
        }
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> TopBar {
        let row = self.context_row();
        let badge = row.map_or(Badge::None, Badge::of);
        let name = self
            .context
            .clone()
            .unwrap_or_else(|| "No context".to_owned());
        let tooltip = match row {
            Some(row) => format!(
                "{} as {} · Switch context (⌘⇧K)",
                model::server_label(row),
                row.user
            ),
            None => "Switch context (⌘⇧K)".to_owned(),
        };
        let mut context = ContextPill::new("context-pill", name)
            .tooltip(tooltip)
            .on_click(
                cx.listener(|this, _, window, cx| this.pick_context(&PickContext, window, cx)),
            );
        if let Some(label) = badge.label() {
            context = context.chip(label).danger(true);
        }
        // Apply works in one namespace: with every namespace shown, the
        // pill names the one it will use.
        let (label, tooltip) = match (&self.namespace, self.view) {
            (Some(ns), _) => (ns.clone(), "Switch namespace (⌘⇧N)".to_owned()),
            (None, View::Apply) => {
                let ns = self.apply_namespace().0;
                (
                    ns.clone(),
                    format!(
                        "Apply needs one namespace: objects without one go to {ns}. Switch \
                         namespace (⌘⇧N)"
                    ),
                )
            }
            (None, _) => (
                "all namespaces".to_owned(),
                "Switch namespace (⌘⇧N)".to_owned(),
            ),
        };
        let namespace = ContextPill::new("namespace-pill", label)
            .tooltip(tooltip)
            .on_click(
                cx.listener(|this, _, window, cx| this.pick_namespace(&PickNamespace, window, cx)),
            );
        let pending = self.approvals.read(cx).count();
        TopBar::new("capstan")
            .integrated(true)
            .pill(context)
            .separator()
            .pill(namespace)
            .search_label("Search resources or run a command")
            .on_search(cx.listener(|this, _, window, cx| {
                this.open_command_palette(&OpenCommandPalette, window, cx);
            }))
            .approvals(
                pending,
                cx.listener(|this, _, window, cx| {
                    this.focus_approvals(&FocusApprovals, window, cx)
                }),
            )
            .on_settings(
                cx.listener(|this, _, window, cx| this.open_settings(&OpenSettings, window, cx)),
            )
    }

    fn render_nav(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let count = |kind: &str| -> SharedString {
            self.counts
                .get(kind)
                .map(ToString::to_string)
                .unwrap_or_default()
                .into()
        };
        let mut nav = Nav::new("capstan-nav");
        for (title, kinds) in GROUPS {
            let mut group = NavGroup::new(*title);
            for name in *kinds {
                let Some(kind) = KINDS.iter().find(|k| k.kind == *name) else {
                    continue;
                };
                let mut item = NavItem::new(format!("kind-{}", kind.arg), kind.label)
                    .icon(kind_icon(kind.kind));
                item = match (kind.kind, self.event_warnings) {
                    // Events count their warnings, in the accent.
                    ("Event", Some(w)) if w > 0 => item.count(w.to_string()).attention(),
                    _ => item.count(count(kind.kind)),
                };
                group = group.item(item);
            }
            if *title == "Network" {
                let forwards = self.forwards.len();
                let mut item = NavItem::new(NAV_FORWARDS, "Port forwards")
                    .icon(IconName::ExternalLink)
                    .count(forwards.to_string());
                if forwards > 0 {
                    item = item.attention();
                }
                group = group.item(item);
            }
            nav = nav.group(group);
        }
        nav = nav.group(
            NavGroup::new("Tools")
                .item(NavItem::new(NAV_APPLY, "Apply manifest").icon(IconName::ArrowDown)),
        );
        let active: SharedString = match self.view {
            View::Resources => format!("kind-{}", self.kind().arg).into(),
            View::Apply => NAV_APPLY.into(),
            View::Forwards => NAV_FORWARDS.into(),
        };
        div()
            .w(NAV_WIDTH)
            .flex_none()
            .h_full()
            .border_r_1()
            .border_color(theme::HAIRLINE)
            .child(
                nav.active(active)
                    .on_select(
                        cx.listener(|this, id: &SharedString, _, cx| match id.as_ref() {
                            NAV_APPLY => this.show(View::Apply, cx),
                            NAV_FORWARDS => this.show(View::Forwards, cx),
                            id => {
                                let arg = id.trim_start_matches("kind-");
                                if let Some(ix) = KINDS.iter().position(|k| k.arg == arg) {
                                    this.set_kind(ix, cx);
                                }
                            }
                        }),
                    ),
            )
    }

    /// The list page: its header (title, where, how many, when; the filter;
    /// Apply manifest) and the list, the inspector beside it when an object
    /// is picked.
    fn render_resources(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let kind = self.kind();
        if self.context.is_none() {
            let body = match &self.list_error {
                None if self.list.is_none() => LoadingState::new()
                    .caption("Reading the kubeconfig")
                    .into_any_element(),
                Some(e) => ErrorState::new(e.clone())
                    .title("Couldn't read the kubeconfig")
                    .on_retry(|window, cx| window.dispatch_action(Box::new(Refresh), cx))
                    .into_any_element(),
                None => EmptyState::new("No context yet.")
                    .icon(IconName::Map)
                    .detail("Capstan shows one kubeconfig context at a time.")
                    .action("Pick a context", |window, cx| {
                        window.dispatch_action(Box::new(PickContext), cx);
                    })
                    .primary()
                    .into_any_element(),
            };
            return div().size_full().child(body).into_any_element();
        }
        let shown = self.objects.read(cx).visible_rows().count();
        let total = self.table.as_ref().map_or(0, |t| t.rows.len());
        let mut subtitle = self.place(kind.namespaced);
        if self.table.is_some() {
            subtitle.push_str(" · ");
            subtitle.push_str(&if shown == total {
                model::plural(total, "object")
            } else {
                format!("{shown} of {}", model::plural(total, "object"))
            });
        }
        if self.table.as_ref().is_some_and(|t| t.truncated) {
            subtitle.push_str(" · first 2000: narrow the namespace");
        }
        if let Some(at) = self.refreshed {
            subtitle.push_str(&format!(" · refreshed {}", ago(at.elapsed())));
        }
        let header = PageHeader::new(kind.label)
            .subtitle(subtitle)
            .child(
                div()
                    .w(if self.picked.is_some() {
                        px(180.)
                    } else {
                        px(240.)
                    })
                    .child(Input::new(&self.filter).small()),
            )
            // Beside an inspector the nav's Tools entry is enough.
            .when(
                self.picked.is_none() && !matches!(kind.kind, "Event" | "Node"),
                |h| {
                    h.child(
                        primary_button("page-apply", "Apply manifest")
                            .on_click(cx.listener(|this, _, _, cx| this.show(View::Apply, cx))),
                    )
                },
            );
        let main = ui::v_flex().size_full().min_w_0().child(header).child(
            div()
                .flex_1()
                .min_h_0()
                .px(theme::SPACE_24)
                .child(self.objects.clone()),
        );
        if self.picked.is_some() {
            let inspector = self.render_inspector(window, cx);
            ui::inspector_split("resources-split", main, inspector, INSPECTOR_WIDTH)
                .into_any_element()
        } else {
            main.into_any_element()
        }
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let note = SharedString::from(self.api.note());
        let prod = self.context_row().is_some_and(|r| r.prod);
        let place = model::place_label(self.context.as_deref(), self.namespace.as_deref());
        let forwards = self.forwards.len();
        status::bar(cx)
            .child(status::backend_indicator(self.api.mode(), note, cx))
            .child(
                ui::h_flex()
                    .gap(theme::SPACE_6)
                    .when(prod, |el| el.text_color(theme::DANGER))
                    .child(place)
                    .when(prod, |el| el.child("· PROD")),
            )
            .child(div().flex_1())
            .when(forwards > 0, |el| {
                el.child(
                    div()
                        .id("status-forwards")
                        .cursor_pointer()
                        .hover(|s| s.text_color(theme::TEXT))
                        .child(model::plural(forwards, "forward"))
                        .on_click(cx.listener(|this, _, _, cx| this.show(View::Forwards, cx))),
                )
            })
            .child(
                div()
                    .id("status-refresh")
                    .cursor_pointer()
                    .hover(|s| s.text_color(theme::TEXT))
                    .child(match self.auto_refresh {
                        Some(secs) => format!("auto-refresh {secs}s"),
                        None => "auto-refresh off".to_owned(),
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_auto_refresh(&ToggleAutoRefresh, window, cx);
                    })),
            )
    }
}

impl Render for CapstanApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let main = match self.view {
            View::Resources => self.render_resources(window, cx),
            View::Apply => self.render_apply(cx),
            View::Forwards => self.render_forwards(cx),
        };
        let top_bar = self.render_top_bar(cx);
        let nav = self.render_nav(cx).into_any_element();
        let status_bar = self.render_status_bar(cx).into_any_element();
        ui::v_flex()
            .id("capstan-app")
            .key_context(APP_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::refresh))
            .on_action(cx.listener(|this, _: &CloseInspector, _, cx| this.close_inspector(cx)))
            .on_action(cx.listener(Self::toggle_auto_refresh))
            .on_action(cx.listener(Self::pick_context))
            .on_action(cx.listener(Self::pick_namespace))
            .on_action(cx.listener(Self::open_command_palette))
            .on_action(cx.listener(Self::focus_approvals))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::show_resources))
            .on_action(cx.listener(Self::show_apply))
            .on_action(cx.listener(Self::show_forwards))
            .relative()
            .size_full()
            .bg(theme::BG)
            .text_color(theme::TEXT)
            .font_family(theme::FONT_FAMILY)
            .text_body()
            .child(top_bar)
            .child(
                ui::h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(nav)
                    .child(div().flex_1().min_w_0().h_full().child(main)),
            )
            .child(status_bar)
            // Non-modal: the rest of the window stays usable.
            .child(approvals::dock(
                self.approvals.clone(),
                DockCorner::BottomLeft,
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_read_as_people_say_them() {
        assert_eq!(ago(Duration::from_millis(400)), "just now");
        assert_eq!(ago(Duration::from_secs(12)), "12s ago");
        assert_eq!(ago(Duration::from_secs(130)), "2m ago");
        assert_eq!(ago(Duration::from_secs(7300)), "2h ago");
    }
}
