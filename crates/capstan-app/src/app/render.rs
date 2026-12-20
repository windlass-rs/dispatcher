//! Drawing the window: the header (the context, always visible, with its
//! badge; the namespace), the kinds, the table over the detail, the apply
//! panel, the forwards, the status bar and the approval cards; and the
//! context picker it opens.

use capstan_core::actions::TableOutput;
use gpui::{
    AnyElement, AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use windlass_ui::status;

use super::{CapstanApp, Tab, View};
use crate::{
    actions::{
        APP_CONTEXT, FocusApprovals, OpenCommandPalette, OpenSettings, PickContext, Refresh,
        ToggleAutoRefresh,
    },
    contexts::{self, ContextPicker, PickerEvent},
    model::{self, Badge, KINDS},
    ui::{
        self, ActiveTheme as _, Button, ButtonVariants as _, Checkbox, Disableable as _, Editor,
        IconName, Input, Select, Sizable as _, Tab as UiTab, TabBar,
    },
};

/// The most log lines drawn (the newest); the copy has them all.
const LOG_LINES: usize = 3000;

/// `text`'s last `max` lines.
fn last_lines(text: &str, max: usize) -> (String, usize) {
    let total = text.lines().count();
    if total <= max {
        return (text.to_owned(), 0);
    }
    let skip = total - max;
    (text.lines().skip(skip).collect::<Vec<_>>().join("\n"), skip)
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
        ui::open_view_dialog(picker.into(), focus, window, cx);
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let row = self.context_row();
        let badge = row.map_or(Badge::None, Badge::of);
        let name = self
            .context
            .clone()
            .unwrap_or_else(|| "No context".to_owned());
        let border = match badge {
            Badge::Prod => theme.danger,
            Badge::LooksProd => theme.warning,
            Badge::None => theme.border,
        };
        let server = row.map(model::server_label).unwrap_or_default();
        ui::h_flex()
            .h(px(40.))
            .px_2()
            .gap_2()
            .flex_none()
            .border_b_1()
            .border_color(border)
            .bg(theme.title_bar)
            .child(
                ui::h_flex()
                    .id("context-button")
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(border)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.accent))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(name),
                    )
                    .children(contexts::badge(badge, cx))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .max_w(px(260.))
                            .truncate()
                            .child(server),
                    )
                    .tooltip(|window, cx| {
                        ui::text_tooltip("Switch context (⌘⇧K)".into(), window, cx)
                    })
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(PickContext), cx)),
            )
            .child(
                div()
                    .w(px(220.))
                    .child(Select::new(&self.ns_select).small()),
            )
            .child(div().flex_1())
            .child(
                Checkbox::new("auto-refresh")
                    .label(format!("Auto-refresh {}s", self.refresh_secs))
                    .checked(self.auto_refresh.is_some())
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(ToggleAutoRefresh), cx);
                    }),
            )
            .child(
                Button::new("refresh")
                    .ghost()
                    .small()
                    .icon(IconName::Redo)
                    .tooltip("Refresh (⌘R)")
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(Refresh), cx)),
            )
            .child(
                Button::new("palette")
                    .ghost()
                    .small()
                    .icon(IconName::Search)
                    .tooltip("Command palette (⌘K)")
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(OpenCommandPalette), cx)
                    }),
            )
            .child(
                Button::new("settings")
                    .ghost()
                    .small()
                    .icon(IconName::Settings)
                    .tooltip("Settings (⌘,)")
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenSettings), cx)),
            )
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (accent, muted) = (theme.accent, theme.muted_foreground);
        let item = |id: SharedString, label: String, selected: bool| {
            div()
                .id(id)
                .px_3()
                .py_1()
                .text_sm()
                .rounded(px(4.))
                .cursor_pointer()
                .when(selected, |el| el.bg(accent))
                .hover(move |s| s.bg(accent))
                .child(label)
        };
        let kinds = KINDS.iter().enumerate().map(|(ix, kind)| {
            let selected = self.view == View::Resources && ix == self.kind;
            item(
                SharedString::from(format!("kind-{}", kind.arg)),
                kind.label.to_owned(),
                selected,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.set_kind(ix, cx)))
        });
        let forwards = self.forwards.len();
        ui::v_flex()
            .size_full()
            .p_1()
            .gap_0p5()
            .child(
                div()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .text_xs()
                    .text_color(muted)
                    .child("RESOURCES"),
            )
            .children(kinds)
            .child(
                div()
                    .px_3()
                    .pt_3()
                    .pb_1()
                    .text_xs()
                    .text_color(muted)
                    .child("TOOLS"),
            )
            .child(
                item(
                    "view-apply".into(),
                    "Apply manifest".to_owned(),
                    self.view == View::Apply,
                )
                .on_click(cx.listener(|this, _, _, cx| this.show(View::Apply, cx))),
            )
            .child(
                item(
                    "view-forwards".into(),
                    if forwards == 0 {
                        "Port forwards".to_owned()
                    } else {
                        format!("Port forwards ({forwards})")
                    },
                    self.view == View::Forwards,
                )
                .on_click(cx.listener(|this, _, _, cx| this.show(View::Forwards, cx))),
            )
    }

    fn render_table(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let kind = self.kind();
        let place = if kind.namespaced {
            match &self.namespace {
                Some(ns) => format!("{} in {ns}", kind.label),
                None => format!("{} in every namespace", kind.label),
            }
        } else {
            kind.label.to_owned()
        };
        let count = self.table.as_ref().map(|t| t.rows.len());
        let truncated = self.table.as_ref().is_some_and(|t| t.truncated);
        let body = if let Some(error) = &self.table_error {
            div()
                .id("table-error")
                .p_3()
                .text_sm()
                .text_color(theme.danger)
                .child(error.clone())
                .into_any_element()
        } else if self.context.is_none() {
            div()
                .p_3()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(match &self.list_error {
                    Some(e) => format!("No contexts: {e}"),
                    None => "No context yet: pick one (⌘⇧K).".to_owned(),
                })
                .into_any_element()
        } else {
            div()
                .size_full()
                .child(ui::grid::grid(&self.grid))
                .into_any_element()
        };
        ui::v_flex()
            .size_full()
            .child(
                ui::h_flex()
                    .h(px(30.))
                    .px_2()
                    .gap_2()
                    .flex_none()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(div().text_color(theme.foreground).child(place))
                    .children(count.map(|n| model::plural(n, "object")))
                    .when(truncated, |el| {
                        el.child(
                            div()
                                .text_color(theme.warning)
                                .child("truncated at 2000: narrow the namespace"),
                        )
                    })
                    .when(self.table_loading, |el| el.child("loading…")),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_detail(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(picked) = self.picked.clone() else {
            return div()
                .p_3()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child("Pick a row to see its YAML, events, logs and actions.")
                .into_any_element();
        };
        let verbs = model::verbs(picked.kind.kind);
        let context = self.context.clone().unwrap_or_default();
        let tabs = Tab::of(picked.kind.kind);
        let selected = tabs.iter().position(|t| *t == self.tab).unwrap_or(0);
        let button = |id: &'static str, label: &'static str| Button::new(id).xsmall().label(label);
        let actions = ui::h_flex()
            .gap_1()
            .when(verbs.scale, |el| {
                el.child(
                    button("scale", "Scale…")
                        .on_click(cx.listener(|this, _, window, cx| this.scale(window, cx))),
                )
            })
            .when(verbs.restart, |el| {
                el.child(
                    button("restart", "Restart")
                        .on_click(cx.listener(|this, _, window, cx| this.restart(window, cx))),
                )
            })
            .when(verbs.undo, |el| {
                el.child(
                    button("undo", "Undo")
                        .on_click(cx.listener(|this, _, window, cx| this.undo(window, cx))),
                )
            })
            .when(verbs.forward, |el| {
                el.child(
                    button("forward", "Forward…")
                        .on_click(cx.listener(|this, _, window, cx| this.forward(window, cx))),
                )
            })
            .when(verbs.reveal, |el| {
                el.child(
                    button("reveal", "Reveal…")
                        .on_click(cx.listener(|this, _, window, cx| this.reveal(window, cx))),
                )
            })
            .when(verbs.delete, |el| {
                el.child(
                    button("delete", "Delete…")
                        .danger()
                        .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx))),
                )
            });
        let content = match self.tab {
            Tab::Yaml => self.render_yaml(cx),
            Tab::Events => self.render_events(cx),
            Tab::Logs => self.render_logs(cx),
            Tab::Exec => self.render_exec(cx),
        };
        let theme = cx.theme();
        ui::v_flex()
            .size_full()
            .child(
                ui::h_flex()
                    .h(px(32.))
                    .px_2()
                    .gap_2()
                    .flex_none()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(picked.place(&context)),
                    )
                    .child(actions),
            )
            .child(
                TabBar::new("detail-tabs")
                    .underline()
                    .small()
                    .px_2()
                    .selected_index(selected)
                    .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                        if let Some(tab) = Tab::of(picked.kind.kind).get(*ix) {
                            this.set_tab(*tab, cx);
                        }
                    }))
                    .children(tabs.iter().map(|t| UiTab::new().label(t.label()))),
            )
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }

    /// Monospace text, scrolling both ways.
    fn mono(id: &'static str, text: String, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let theme = cx.theme();
        div()
            .id(id)
            .size_full()
            .overflow_scroll()
            .p_2()
            .font_family(theme.mono_font_family.clone())
            .text_xs()
            .whitespace_nowrap()
            .child(text)
    }

    fn render_yaml(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        if let Some(error) = &self.detail.error {
            return div()
                .p_3()
                .text_sm()
                .text_color(theme.danger)
                .child(error.clone())
                .into_any_element();
        }
        let yaml = match (&self.detail.yaml, self.detail.loading) {
            (Some(yaml), _) => yaml.clone(),
            (None, true) => "Loading…".to_owned(),
            (None, false) => String::new(),
        };
        let revealed = self.detail.revealed.as_ref().map(|out| {
            let lines: Vec<String> = out
                .data
                .iter()
                .map(|(k, v)| {
                    if out.binary.contains(k) {
                        format!("{k} (base64) = {v}")
                    } else {
                        format!("{k} = {v}")
                    }
                })
                .collect();
            ui::v_flex()
                .flex_none()
                .m_2()
                .p_2()
                .gap_1()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.warning)
                .child(
                    ui::h_flex()
                        .gap_2()
                        .text_xs()
                        .text_color(theme.warning)
                        .child(
                            div()
                                .flex_1()
                                .child("Revealed values: shown in clear, here only"),
                        )
                        .child(
                            Button::new("hide-revealed")
                                .xsmall()
                                .label("Hide")
                                .on_click(cx.listener(|this, _, _, cx| this.hide_revealed(cx))),
                        ),
                )
                .child(
                    div()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .child(lines.join("\n")),
                )
        });
        ui::v_flex()
            .size_full()
            .children(revealed)
            .child(div().flex_1().min_h_0().child(Self::mono("yaml", yaml, cx)))
            .into_any_element()
    }

    fn render_events(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(events) = &self.detail.events else {
            return div()
                .p_3()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(if self.detail.loading {
                    "Loading…"
                } else {
                    "No events."
                })
                .into_any_element();
        };
        if events.rows.is_empty() {
            return div()
                .p_3()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child("No events for this object (they expire after an hour).")
                .into_any_element();
        }
        Self::mono("events", table_text(events), cx).into_any_element()
    }

    /// The container buttons (logs and exec), when there is a choice.
    fn container_picker(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let containers = self.containers();
        if containers.len() < 2 {
            return None;
        }
        let chosen = self.detail.container.clone();
        Some(
            ui::h_flex()
                .gap_1()
                .children(containers.into_iter().enumerate().map(|(ix, name)| {
                    let selected =
                        chosen.as_deref() == Some(name.as_str()) || (chosen.is_none() && ix == 0);
                    let pick = name.clone();
                    Button::new(SharedString::from(format!("container-{name}")))
                        .xsmall()
                        .when(selected, |b| b.primary())
                        .when(!selected, |b| b.ghost())
                        .label(name)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_container(Some(pick.clone()), cx);
                        }))
                })),
        )
    }

    fn render_logs(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, danger) = (theme.muted_foreground, theme.danger);
        let status = match (&self.detail.logs, &self.detail.logs_error) {
            (_, Some(e)) => Some(div().text_color(danger).child(e.clone())),
            (Some(out), None) => Some(div().text_color(muted).child(format!(
                "{} · {}{}",
                out.pods.join(", "),
                model::plural(out.lines, "line"),
                if out.truncated { " · truncated" } else { "" }
            ))),
            (None, None) => None,
        };
        let (text, skipped) = match &self.detail.logs {
            Some(out) if out.text.is_empty() => ("No log lines.".to_owned(), 0),
            Some(out) => last_lines(&out.text, LOG_LINES),
            None if self.detail.logs_loading => ("Loading…".to_owned(), 0),
            None => (String::new(), 0),
        };
        let text = if skipped > 0 {
            format!("… {skipped} older lines not drawn\n{text}")
        } else {
            text
        };
        let picker = self.container_picker(cx);
        ui::v_flex()
            .size_full()
            .child(
                ui::h_flex()
                    .p_2()
                    .gap_2()
                    .flex_none()
                    .text_xs()
                    .children(picker)
                    .child(div().text_color(muted).child("tail"))
                    .child(div().w(px(64.)).child(Input::new(&self.tail).xsmall()))
                    .child(div().w(px(110.)).child(Input::new(&self.since).xsmall()))
                    .child(
                        Checkbox::new("logs-previous")
                            .label("previous")
                            .checked(self.previous)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.set_previous(*checked, cx);
                            })),
                    )
                    .child(
                        Checkbox::new("logs-follow")
                            .label("follow")
                            .checked(self.follow)
                            .on_click(cx.listener(|this, checked: &bool, window, cx| {
                                this.set_follow(*checked, window, cx);
                            })),
                    )
                    .child(
                        Button::new("logs-reload")
                            .xsmall()
                            .label("Read")
                            .on_click(cx.listener(|this, _, _, cx| this.load_logs(cx))),
                    )
                    .children(status),
            )
            .child(div().flex_1().min_h_0().child(Self::mono("logs", text, cx)))
            .into_any_element()
    }

    fn render_exec(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, danger, success) = (theme.muted_foreground, theme.danger, theme.success);
        let picker = self.container_picker(cx);
        let result = match (&self.detail.exec, &self.detail.exec_error) {
            (_, Some(e)) => div()
                .p_2()
                .text_sm()
                .text_color(danger)
                .child(e.clone())
                .into_any_element(),
            (Some(out), None) => {
                let code = match (out.exit_code, out.timed_out) {
                    (_, true) => "timed out".to_owned(),
                    (Some(code), false) => format!("exit {code}"),
                    (None, false) => "no exit code".to_owned(),
                };
                let mut notes = vec![
                    code.clone(),
                    format!("{}/{}", out.pod, out.container),
                    out.command.clone(),
                ];
                if out.truncated {
                    notes.push("output cut at 64 KiB".to_owned());
                }
                if out.masked > 0 {
                    notes.push(format!("{} masked", model::plural(out.masked, "value")));
                }
                let ok = out.exit_code == Some(0);
                let mut text = out.stdout.clone();
                if !out.stderr.is_empty() {
                    text = format!("{text}\n--- stderr ---\n{}", out.stderr);
                }
                ui::v_flex()
                    .size_full()
                    .child(
                        div()
                            .px_2()
                            .text_xs()
                            .text_color(if ok { success } else { danger })
                            .child(notes.join(" · ")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .child(Self::mono("exec-out", text, cx)),
                    )
                    .into_any_element()
            }
            (None, None) => div()
                .p_2()
                .text_xs()
                .text_color(muted)
                .child(
                    "Runs one command in the container, without a shell or a terminal, and shows \
                     what it printed and its exit code. Secret values in the output are masked.",
                )
                .into_any_element(),
        };
        ui::v_flex()
            .size_full()
            .child(
                ui::h_flex()
                    .p_2()
                    .gap_2()
                    .flex_none()
                    .children(picker)
                    .child(div().flex_1().child(Input::new(&self.command).small()))
                    .child(
                        Button::new("exec-run")
                            .small()
                            .primary()
                            .label(if self.detail.exec_running {
                                "Running…"
                            } else {
                                "Run"
                            })
                            .disabled(self.detail.exec_running)
                            .on_click(cx.listener(|this, _, window, cx| this.run_exec(window, cx))),
                    ),
            )
            .child(div().flex_1().min_h_0().child(result))
            .into_any_element()
    }

    fn render_apply(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let context = self.context.clone().unwrap_or_default();
        let namespace = self
            .namespace
            .clone()
            .unwrap_or_else(|| "default".to_owned());
        let current = self.dry_run_current(cx);
        let result = match (&self.dry_run, &self.dry_run_error) {
            (_, Some(e)) => div()
                .p_2()
                .text_sm()
                .text_color(theme.danger)
                .child(e.clone())
                .into_any_element(),
            (Some((_, out)), None) => ui::v_flex()
                .p_2()
                .gap_2()
                .size_full()
                .child(div().text_sm().child(format!(
                    "Dry run: {}{}",
                    out.summary,
                    if current {
                        ""
                    } else {
                        " (the manifest changed since)"
                    }
                )))
                .child(windlass_ui::diff::diff_view(
                    "dry-run-diff",
                    &out.diff,
                    px(2000.),
                    cx,
                ))
                .into_any_element(),
            (None, None) => div()
                .p_2()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(
                    "Paste a manifest (YAML, `---` between documents, or JSON), run the dry run \
                     to see the server-side diff, then apply it. Objects without a namespace go \
                     to the one in the header.",
                )
                .into_any_element(),
        };
        let theme = cx.theme();
        ui::v_flex()
            .size_full()
            .child(
                ui::h_flex()
                    .h(px(32.))
                    .px_2()
                    .gap_2()
                    .flex_none()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .child(format!("Apply to {context}/{namespace}")),
                    )
                    .child(
                        Button::new("dry-run")
                            .small()
                            .label(if self.applying {
                                "Running…"
                            } else {
                                "Dry run"
                            })
                            .disabled(self.applying)
                            .on_click(cx.listener(|this, _, window, cx| this.dry_run(window, cx))),
                    )
                    .child(
                        Button::new("apply")
                            .small()
                            .primary()
                            .label("Apply…")
                            .disabled(!current || self.applying)
                            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    ),
            )
            .child(
                div().flex_1().min_h_0().child(
                    ui::v_resizable("apply-split")
                        .child(
                            ui::resizable_panel()
                                .size(px(320.))
                                .size_range(px(120.)..px(2000.))
                                .child(Editor::new(&self.manifest).h(gpui::relative(1.))),
                        )
                        .child(
                            ui::resizable_panel().size_range(px(80.)..px(2000.)).child(
                                div()
                                    .id("apply-result")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .child(result),
                            ),
                        ),
                ),
            )
            .into_any_element()
    }

    fn render_forwards(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let rows: Vec<_> = self
            .forwards
            .iter()
            .map(|f| {
                let (shown, stop_id) = (f.shown().to_owned(), f.id.clone());
                // A browser only for ports that look like HTTP; a database's
                // address is copied for its client.
                let action = if f.is_http() {
                    let url = f.url.clone();
                    Button::new(SharedString::from(format!("open-{}", f.id)))
                        .xsmall()
                        .label("Open in browser")
                        .on_click(move |_, _, cx| cx.open_url(&url))
                } else {
                    let address = f.address.clone();
                    Button::new(SharedString::from(format!("copy-{}", f.id)))
                        .xsmall()
                        .label("Copy address")
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(address.clone()));
                        })
                };
                let mut notes = vec![
                    format!("{}/{}", f.context, f.namespace),
                    format!("pod {} port {}", f.pod, f.pod_port),
                    format!("by {}", f.started_by),
                    format!(
                        "{} · {} open",
                        model::plural(
                            usize::try_from(f.connections).unwrap_or(usize::MAX),
                            "connection"
                        ),
                        f.active
                    ),
                ];
                if let Some(e) = &f.last_error {
                    notes.push(format!("last error: {e}"));
                }
                ui::h_flex()
                    .id(SharedString::from(format!("forward-{}", f.id)))
                    .gap_3()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        ui::v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                ui::h_flex()
                                    .gap_2()
                                    .text_sm()
                                    .child(
                                        div().font_weight(gpui::FontWeight::SEMIBOLD).child(shown),
                                    )
                                    .child(format!("→ {} port {}", f.target, f.port))
                                    .when(f.prod, |el| {
                                        el.children(contexts::badge(Badge::Prod, cx))
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .truncate()
                                    .child(notes.join(" · ")),
                            ),
                    )
                    .child(action)
                    .child(
                        Button::new(SharedString::from(format!("stop-{}", f.id)))
                            .xsmall()
                            .danger()
                            .label("Stop")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.stop_forward(stop_id.clone(), window, cx);
                            })),
                    )
            })
            .collect();
        let empty = rows.is_empty();
        ui::v_flex()
            .size_full()
            .child(
                ui::h_flex()
                    .h(px(32.))
                    .px_2()
                    .flex_none()
                    .border_b_1()
                    .border_color(border)
                    .text_sm()
                    .child("Port forwards"),
            )
            .child(
                div()
                    .id("forward-rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows)
                    .when(empty, |el| {
                        el.child(div().p_3().text_sm().text_color(muted).child(
                            "No forwards. Start one from a pod, a Service or a workload \
                             (Forward…): it runs in the daemon until stopped, its pod goes away, \
                             or 30 minutes without a connection.",
                        ))
                    }),
            )
            .into_any_element()
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let pending = self.approvals.read(cx).count();
        let note = SharedString::from(self.api.note());
        let row = self.context_row();
        let prod = row.is_some_and(|r| r.prod);
        let place = match (&self.context, &self.namespace) {
            (Some(c), Some(ns)) => format!("{c} · {ns}"),
            (Some(c), None) => format!("{c} · every namespace"),
            (None, _) => "No context".to_owned(),
        };
        let theme = cx.theme();
        let (danger, muted) = (theme.danger, theme.muted_foreground);
        let badge = status::approvals_badge(
            pending,
            |_, window, cx| window.dispatch_action(Box::new(FocusApprovals), cx),
            cx,
        );
        let forwards = self.forwards.len();
        status::bar(cx)
            .child(status::backend_indicator(self.api.mode(), note, cx))
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .when(prod, |el| el.text_color(danger))
                    .child(if prod {
                        format!("{place} · PROD")
                    } else {
                        place
                    }),
            )
            .when(forwards > 0, |el| {
                el.child(
                    div()
                        .text_color(muted)
                        .child(model::plural(forwards, "forward")),
                )
            })
            .child(match self.auto_refresh {
                Some(secs) => format!("refresh {secs}s"),
                None => "refresh off".to_owned(),
            })
            .children(badge)
    }
}

/// An event table as aligned text.
fn table_text(table: &TableOutput) -> String {
    let widths: Vec<usize> = (0..table.columns.len())
        .map(|col| {
            table
                .rows
                .iter()
                .map(|r| r.get(col).map_or(0, |c| c.chars().count()))
                .chain(std::iter::once(table.columns[col].chars().count()))
                .max()
                .unwrap_or(0)
                .min(60)
        })
        .collect();
    let line = |cells: &[String]| {
        cells
            .iter()
            .enumerate()
            .map(|(ix, c)| format!("{c:<w$}", w = widths.get(ix).copied().unwrap_or(0)))
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_owned()
    };
    std::iter::once(line(&table.columns))
        .chain(table.rows.iter().map(|r| line(r)))
        .collect::<Vec<_>>()
        .join("\n")
}

impl Render for CapstanApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_namespace_select(window, cx);
        let main = match self.view {
            View::Resources => ui::v_resizable("table-detail")
                .child(
                    ui::resizable_panel()
                        .size(px(340.))
                        .size_range(px(120.)..px(2000.))
                        .child(self.render_table(cx)),
                )
                .child(
                    ui::resizable_panel()
                        .size_range(px(160.)..px(2000.))
                        .child(self.render_detail(cx)),
                )
                .into_any_element(),
            View::Apply => self.render_apply(cx),
            View::Forwards => self.render_forwards(cx),
        };
        let body = div().flex_1().min_h_0().child(
            ui::h_resizable("main")
                .child(
                    ui::resizable_panel()
                        .size(px(200.))
                        .size_range(px(150.)..px(360.))
                        .child(self.render_sidebar(cx)),
                )
                .child(ui::resizable_panel().child(main)),
        );
        let header = self.render_header(cx).into_any_element();
        let status_bar = self.render_status_bar(cx).into_any_element();
        let theme = cx.theme();
        ui::v_flex()
            .id("capstan-app")
            .key_context(APP_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::refresh))
            .on_action(cx.listener(Self::toggle_auto_refresh))
            .on_action(cx.listener(Self::pick_context))
            .on_action(cx.listener(Self::open_command_palette))
            .on_action(cx.listener(Self::focus_approvals))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::show_resources))
            .on_action(cx.listener(Self::show_apply))
            .on_action(cx.listener(Self::show_forwards))
            .relative()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .font_family(theme.font_family.clone())
            .child(header)
            .child(body)
            .child(status_bar)
            // Non-modal: the rest of the window stays usable.
            .child(
                div()
                    .absolute()
                    .right(px(16.))
                    .bottom(px(36.))
                    .child(self.approvals.clone()),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_align_and_logs_keep_the_newest() {
        let table = TableOutput {
            context: "dev".into(),
            kind: "Event".into(),
            namespace: None,
            columns: vec!["TYPE".into(), "MESSAGE".into()],
            rows: vec![vec!["Normal".into(), "Scaled".into()]],
            truncated: false,
        };
        assert_eq!(table_text(&table), "TYPE    MESSAGE\nNormal  Scaled");
        assert_eq!(last_lines("a\nb\nc", 2), ("b\nc".to_owned(), 1));
        assert_eq!(last_lines("a", 2), ("a".to_owned(), 0));
    }
}
