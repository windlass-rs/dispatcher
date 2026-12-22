//! The tool pages: Apply manifest (an editor, the dry run's server-side
//! diff, then Apply… once the dry run is of the manifest shown) and the
//! port forwards (a list, the picked forward in the inspector with Copy
//! address, Open in browser for HTTP, and Stop).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{
    AnyElement, ClipboardItem, Context, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};
use windlass_ui::{
    button::{danger_button, primary_button, secondary_button},
    chip::{self, Tone},
    code::CodeView,
    empty::{EmptyState, ErrorState},
    inspector::{Facts, Inspector},
    page::PageHeader,
    theme::{self, TextScale as _},
};

use super::{CapstanApp, render::INSPECTOR_WIDTH};
use crate::{
    model,
    ui::{self, Editor, IconName},
};

/// How long ago `ms` (Unix milliseconds) was.
fn since_ms(ms: u64) -> Duration {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    Duration::from_millis(now.saturating_sub(ms))
}

impl CapstanApp {
    /// Where Apply puts objects that name no namespace, and whether that is
    /// a fallback because every namespace is shown ([`model::apply_namespace`]).
    pub(crate) fn apply_namespace(&self) -> (String, bool) {
        let context_default = self.context_row().and_then(|c| c.namespace.clone());
        model::apply_namespace(self.namespace.as_deref(), context_default.as_deref())
    }

    pub(crate) fn render_apply(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.dry_run_current(cx);
        let prod = self.context_row().is_none_or(|c| c.prod);
        let (namespace, fallback) = self.apply_namespace();
        let context = self.context.as_deref().unwrap_or("no context");
        let header = PageHeader::new("Apply manifest")
            .subtitle(if fallback {
                format!(
                    "{context} / {namespace} · Apply needs one namespace: objects without one \
                     go here · server-side apply as capstan"
                )
            } else {
                format!(
                    "{context} / {namespace} · objects without a namespace go here · \
                     server-side apply as capstan"
                )
            })
            .when(prod, |h| h.title_suffix(chip::prod_chip()))
            .child(
                secondary_button(
                    "dry-run",
                    if self.applying {
                        "Running…"
                    } else {
                        "Dry run"
                    },
                )
                .when(!self.applying, |b| {
                    b.on_click(cx.listener(|this, _, window, cx| this.dry_run(window, cx)))
                }),
            )
            .child(
                primary_button("apply", "Apply…")
                    .when(!current || self.applying, |b| b.opacity(0.4))
                    .when(current && !self.applying, |b| {
                        b.on_click(cx.listener(|this, _, window, cx| this.apply(window, cx)))
                    }),
            );
        let result = match (&self.dry_run, &self.dry_run_error) {
            (_, Some(e)) => ErrorState::new(e.clone())
                .title("The dry run failed")
                .into_any_element(),
            (Some((_, out)), None) => ui::v_flex()
                .size_full()
                .gap(theme::SPACE_10)
                .child(
                    ui::h_flex()
                        .gap(theme::SPACE_8)
                        .child(chip::state_chip(
                            if current { Tone::Success } else { Tone::Accent },
                            if current {
                                "dry run ok"
                            } else {
                                "manifest changed since"
                            },
                        ))
                        .child(div().min_w_0().truncate().child(out.summary.clone())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(CodeView::diff("dry-run-diff", out.diff.clone()).framed()),
                )
                .into_any_element(),
            (None, None) => EmptyState::new("Paste a manifest, then run the dry run.")
                .icon(IconName::ArrowDown)
                .detail(
                    "YAML (`---` between documents) or JSON. The dry run shows the server-side \
                     diff; Apply… asks once more with the same diff.",
                )
                .into_any_element(),
        };
        ui::v_flex()
            .size_full()
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px(theme::SPACE_24)
                    .pb(theme::SPACE_16)
                    .child(
                        ui::v_resizable("apply-split")
                            .child(
                                ui::resizable_panel()
                                    .size(px(340.))
                                    .size_range(px(120.)..px(2000.))
                                    .child(
                                        div().size_full().pb(theme::SPACE_12).child(
                                            Editor::new(&self.manifest).h(gpui::relative(1.)),
                                        ),
                                    ),
                            )
                            .child(
                                ui::resizable_panel()
                                    .size_range(px(80.)..px(2000.))
                                    .child(div().size_full().pt(theme::SPACE_12).child(result)),
                            ),
                    ),
            )
            .into_any_element()
    }

    pub(crate) fn render_forwards(&self, cx: &mut Context<Self>) -> AnyElement {
        let running = self.forwards.len();
        let open: u64 = self.forwards.iter().map(|f| f.active).sum();
        let header = PageHeader::new("Port forwards").subtitle(format!(
            "{} · {open} connection{} open · run in the daemon, shared with the CLI and agents",
            model::plural(running, "forward"),
            if open == 1 { "" } else { "s" }
        ));
        let main = ui::v_flex().size_full().min_w_0().child(header).child(
            div()
                .flex_1()
                .min_h_0()
                .px(theme::SPACE_24)
                .child(self.forwards_list.clone()),
        );
        let picked = self
            .forward_picked
            .as_ref()
            .and_then(|id| self.forwards.iter().find(|f| &f.id == id));
        let Some(f) = picked else {
            return main.into_any_element();
        };
        let (tone, state) = match (&f.last_error, f.active) {
            (Some(_), _) => (Tone::Danger, "last connection failed".to_owned()),
            (None, 0) => (Tone::Neutral, "idle".to_owned()),
            (None, n) => (Tone::Success, format!("{n} open")),
        };
        let address = f.address.clone();
        let stop_id = f.id.clone();
        let mut inspector = Inspector::new("forward-inspector", "forward", f.shown().to_owned())
            .state(chip::state_chip(tone, state))
            .action(
                secondary_button("copy-address", "Copy address").on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(address.clone()));
                }),
            );
        if f.is_http() {
            let url = f.url.clone();
            inspector = inspector.action(
                secondary_button("open-browser", "Open in browser")
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        inspector = inspector.action(danger_button("stop-forward", "Stop").on_click(
            cx.listener(move |this, _, window, cx| this.stop_forward(stop_id.clone(), window, cx)),
        ));
        let mut facts = Facts::new()
            .fact("Target", format!("{} port {}", f.target, f.port))
            .fact("Pod", format!("{} port {}", f.pod, f.pod_port))
            .fact_element(
                "Context",
                ui::h_flex()
                    .gap(theme::SPACE_8)
                    .child(div().text_mono().child(f.context.clone()))
                    .when(f.prod, |el| el.child(chip::prod_chip())),
            )
            .fact("Namespace", f.namespace.clone())
            .fact("Opened by", f.started_by.clone())
            .fact("Started", super::render::ago(since_ms(f.started_ms)))
            .fact(
                "Connections",
                format!("{} so far, {} open", f.connections, f.active),
            )
            .fact(
                "Stops after",
                format!("{} min without a connection", f.idle_timeout_secs / 60),
            );
        if let Some(e) = &f.last_error {
            facts = facts.fact("Last error", e.clone());
        }
        let inspector = inspector.child(facts).into_any_element();
        ui::inspector_split("forwards-split", main, inspector, INSPECTOR_WIDTH).into_any_element()
    }
}
