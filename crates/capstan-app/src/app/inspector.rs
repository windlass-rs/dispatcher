//! The picked object's inspector: its kind, name and health; the actions
//! its kind has (Scale…, Restart, Undo rollout, Port forward…, Reveal…,
//! Delete…); and the tabs: Overview (facts, labels, the pods it runs, a
//! Secret's revealed values), YAML, Events, Logs and Exec.

use gpui::{
    AnyElement, Context, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use windlass_ui::{
    button::{danger_button, primary_button, secondary_button},
    caption::section_label,
    chip::{self, Tone},
    code::{CodeView, Language},
    empty::{EmptyState, ErrorState, LoadingState},
    inspector::{Facts, Inspector, Tabs},
    theme::{self, TextScale as _},
};

use super::{CapstanApp, Tab};
use crate::{
    model::{self, Picked},
    ui::{self, IconName, Input, Sizable as _},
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

/// The value in `columns`' `name` column of `row`.
fn cell<'a>(columns: &[String], row: &'a [String], name: &str) -> &'a str {
    columns
        .iter()
        .position(|c| c == name)
        .and_then(|ix| row.get(ix))
        .map_or("", String::as_str)
}

impl CapstanApp {
    /// The picked object's row in the list.
    fn picked_row(&self, picked: &Picked) -> Option<&[String]> {
        let table = self.table.as_ref()?;
        (0..table.rows.len())
            .find(|row| model::picked(table, picked.kind, *row).as_ref() == Some(picked))
            .map(|row| table.rows[row].as_slice())
    }

    pub(crate) fn render_inspector(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(picked) = self.picked.clone() else {
            return EmptyState::new("Pick an object to see it here.").into_any_element();
        };
        let verbs = model::verbs(picked.kind.kind);
        let health = self.table.as_ref().and_then(|t| {
            self.picked_row(&picked)
                .and_then(|row| model::health(&t.kind, &t.columns, row))
        });
        let tabs = Tab::of(picked.kind.kind);
        let selected = tabs.iter().position(|t| *t == self.tab).unwrap_or(0);
        let tab_list = tabs.clone();
        let mut inspector = Inspector::new(
            "inspector",
            picked.kind.kind.to_ascii_lowercase(),
            picked.name.clone(),
        )
        .tabs(
            Tabs::new("inspector-tabs", tabs.iter().map(|t| t.label()))
                .selected(selected)
                .on_select(cx.listener(move |this, ix: &usize, _, cx| {
                    if let Some(tab) = tab_list.get(*ix) {
                        this.set_tab(*tab, cx);
                    }
                })),
        );
        if let Some((tone, word)) = health {
            inspector = inspector.state(chip::state_chip(tone, word));
        }
        if verbs.scale {
            inspector = inspector.action(
                secondary_button("scale", "Scale…")
                    .on_click(cx.listener(|this, _, window, cx| this.scale(window, cx))),
            );
        }
        if verbs.restart {
            inspector = inspector.action(
                secondary_button("restart", "Restart")
                    .on_click(cx.listener(|this, _, window, cx| this.restart(window, cx))),
            );
        }
        if verbs.undo {
            inspector = inspector.action(
                secondary_button("undo", "Undo rollout")
                    .on_click(cx.listener(|this, _, window, cx| this.undo(window, cx))),
            );
        }
        if verbs.forward {
            inspector = inspector.action(
                secondary_button("forward", "Port forward…")
                    .on_click(cx.listener(|this, _, window, cx| this.forward(window, cx))),
            );
        }
        if verbs.reveal {
            inspector = inspector.action(
                secondary_button("reveal", "Reveal…")
                    .on_click(cx.listener(|this, _, window, cx| this.reveal(window, cx))),
            );
        }
        if verbs.delete {
            inspector = inspector.action(
                danger_button("delete", "Delete…")
                    .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx))),
            );
        }
        match self.tab {
            Tab::Overview => self.render_overview(inspector, &picked, cx),
            Tab::Yaml => self.render_yaml(inspector, cx),
            Tab::Events => self.render_events(inspector),
            Tab::Logs => self.render_logs(inspector, cx),
            Tab::Exec => self.render_exec(inspector, cx),
        }
    }

    /// The error or loading state of the object's read, if it is one.
    fn detail_state(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(error) = &self.detail.error {
            let owner = cx.weak_entity();
            return Some(
                ErrorState::new(error.clone())
                    .on_retry(move |_, cx| {
                        owner
                            .update(cx, |this, cx| this.load_detail(false, cx))
                            .ok();
                    })
                    .into_any_element(),
            );
        }
        (self.detail.object.is_none() && self.detail.loading)
            .then(|| LoadingState::new().into_any_element())
    }

    fn render_overview(
        &self,
        inspector: Inspector,
        picked: &Picked,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(state) = self.detail_state(cx) {
            return inspector.child(state).into_any_element();
        }
        let Some(object) = self.detail.object.as_ref() else {
            return inspector.into_any_element();
        };
        let mut facts = Facts::new();
        for (label, value) in model::facts(picked.kind.kind, object) {
            facts = facts.fact(label, value);
        }
        let labels = model::labels(object);
        if !labels.is_empty() {
            facts = facts.fact_element(
                "Labels",
                ui::h_flex()
                    .flex_wrap()
                    .gap(theme::SPACE_4)
                    .children(labels.into_iter().map(chip::tag)),
            );
        }
        let revealed = self.render_revealed(cx);
        let pods = self.detail.pods.as_ref().map(|pods| {
            let rows: Vec<_> = pods
                .rows
                .iter()
                .map(|row| {
                    let tone = model::health("Pod", &pods.columns, row)
                        .map_or(Tone::Neutral, |(tone, _)| tone);
                    let restarts = cell(&pods.columns, row, "RESTARTS");
                    ui::h_flex()
                        .h(px(32.))
                        .gap(theme::SPACE_10)
                        .border_t_1()
                        .border_color(theme::HAIRLINE_SOFT)
                        .text_mono()
                        .child(chip::status_dot(tone))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(cell(&pods.columns, row, "NAME").to_owned()),
                        )
                        .child(div().text_color(theme::TEXT_2).child(format!(
                            "{} · {} restart{}",
                            cell(&pods.columns, row, "STATUS"),
                            restarts,
                            if restarts == "1" { "" } else { "s" }
                        )))
                })
                .collect();
            let empty = rows.is_empty();
            ui::v_flex()
                .child(section_label(format!("Pods · {}", pods.rows.len())).pb(theme::SPACE_8))
                .children(rows)
                .when(empty, |el| {
                    el.child(
                        div()
                            .text_color(theme::TEXT_3)
                            .child("No pods match its selector."),
                    )
                })
        });
        inspector
            .children(revealed)
            .child(facts)
            .children(pods)
            .into_any_element()
    }

    /// A Secret's values, once the user asked to see them.
    fn render_revealed(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let out = self.detail.revealed.as_ref()?;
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
        Some(
            ui::v_flex()
                .gap(theme::SPACE_8)
                .p(theme::SPACE_12)
                .rounded(theme::RADIUS)
                .border_1()
                .border_color(theme::ACCENT_SOFT_BORDER)
                .bg(theme::ACCENT_SOFT_BG)
                .child(
                    ui::h_flex()
                        .gap(theme::SPACE_8)
                        .child(
                            div()
                                .flex_1()
                                .text_color(theme::ACCENT)
                                .child("Revealed values: in clear, in this window only"),
                        )
                        .child(
                            secondary_button("hide-revealed", "Hide")
                                .on_click(cx.listener(|this, _, _, cx| this.hide_revealed(cx))),
                        ),
                )
                .child(
                    CodeView::new("revealed", lines.join("\n"))
                        .framed()
                        .max_h(px(200.)),
                )
                .into_any_element(),
        )
    }

    fn render_yaml(&self, inspector: Inspector, cx: &mut Context<Self>) -> AnyElement {
        if let Some(state) = self.detail_state(cx) {
            return inspector.child(state).into_any_element();
        }
        let yaml = self.detail.yaml.clone().unwrap_or_default();
        inspector
            .flush()
            .child(
                CodeView::new("yaml", yaml)
                    .language(Language::Yaml)
                    .line_numbers(true),
            )
            .into_any_element()
    }

    fn render_events(&self, inspector: Inspector) -> AnyElement {
        let Some(events) = &self.detail.events else {
            return inspector
                .child(if self.detail.loading {
                    LoadingState::new().into_any_element()
                } else {
                    EmptyState::new("No events.").into_any_element()
                })
                .into_any_element();
        };
        if events.rows.is_empty() {
            return inspector
                .child(
                    EmptyState::new("No events for this object.")
                        .icon(IconName::Bell)
                        .detail("Events expire after an hour."),
                )
                .into_any_element();
        }
        let mut rows: Vec<&Vec<String>> = events.rows.iter().collect();
        // Newest first.
        rows.sort_by(|a, b| {
            let age = |r: &Vec<String>| {
                model::age_secs(cell(&events.columns, r, "AGE")).unwrap_or(f64::MAX)
            };
            age(a).total_cmp(&age(b))
        });
        let items = rows.into_iter().map(|row| {
            let warning = cell(&events.columns, row, "TYPE") == "Warning";
            ui::v_flex()
                .gap(theme::SPACE_4)
                .py(theme::SPACE_10)
                .border_t_1()
                .border_color(theme::HAIRLINE_SOFT)
                .child(
                    ui::h_flex()
                        .gap(theme::SPACE_8)
                        .child(chip::status_dot(if warning {
                            Tone::Accent
                        } else {
                            Tone::Neutral
                        }))
                        .child(
                            div()
                                .flex_1()
                                .font_weight(theme::WEIGHT_MEDIUM)
                                .child(cell(&events.columns, row, "REASON").to_owned()),
                        )
                        .child(
                            div()
                                .text_caption()
                                .child(cell(&events.columns, row, "AGE").to_owned()),
                        ),
                )
                .child(
                    div()
                        .pl(theme::SPACE_16)
                        .text_color(theme::TEXT_2)
                        .child(cell(&events.columns, row, "MESSAGE").to_owned()),
                )
        });
        inspector
            .child(ui::v_flex().children(items))
            .into_any_element()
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
                .gap(theme::SPACE_4)
                .children(containers.into_iter().enumerate().map(|(ix, name)| {
                    let selected =
                        chosen.as_deref() == Some(name.as_str()) || (chosen.is_none() && ix == 0);
                    let pick = name.clone();
                    secondary_button(SharedString::from(format!("container-{name}")), name)
                        .text_mono()
                        .when(selected, |b| {
                            b.bg(theme::RAISED).border_color(theme::ACCENT_SOFT_BORDER)
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_container(Some(pick.clone()), cx);
                        }))
                })),
        )
    }

    /// A toolbar over a flush body: padded, with a hairline under it.
    fn toolbar() -> gpui::Div {
        ui::h_flex()
            .flex_none()
            .flex_wrap()
            .gap(theme::SPACE_6)
            .px(theme::SPACE_20)
            .py(theme::SPACE_10)
            .border_b_1()
            .border_color(theme::HAIRLINE)
    }

    fn render_logs(&self, inspector: Inspector, cx: &mut Context<Self>) -> AnyElement {
        let status = match (&self.detail.logs, &self.detail.logs_error) {
            (_, Some(e)) => Some(div().text_color(theme::DANGER).child(e.clone())),
            (Some(out), None) => Some(div().text_caption().child(format!(
                "{} · {}{}",
                out.pods.join(", "),
                model::plural(out.lines, "line"),
                if out.truncated { " · truncated" } else { "" }
            ))),
            (None, None) => None,
        };
        let body = match &self.detail.logs {
            Some(out) if out.text.is_empty() => EmptyState::new("No log lines.")
                .detail("Try a longer `since`, or the previous container.")
                .into_any_element(),
            Some(out) => {
                let (text, skipped) = last_lines(&out.text, LOG_LINES);
                let text = if skipped > 0 {
                    format!("… {skipped} older lines not drawn\n{text}")
                } else {
                    text
                };
                CodeView::new("logs", text).into_any_element()
            }
            None if self.detail.logs_loading => LoadingState::new()
                .caption("Reading the logs")
                .into_any_element(),
            None => div().into_any_element(),
        };
        let label = |text: &'static str| div().text_caption().child(text);
        let toolbar = Self::toolbar()
            .children(self.container_picker(cx))
            .child(label("tail"))
            .child(div().w(px(56.)).child(Input::new(&self.tail).small()))
            .child(label("since"))
            .child(div().w(px(72.)).child(Input::new(&self.since).small()))
            .child(
                ui::Switch::new("logs-previous")
                    .small()
                    .label("previous")
                    .checked(self.previous)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.set_previous(*checked, cx);
                    })),
            )
            .child(
                ui::Switch::new("logs-follow")
                    .small()
                    .label("follow")
                    .checked(self.follow)
                    .on_click(cx.listener(|this, checked: &bool, window, cx| {
                        this.set_follow(*checked, window, cx);
                    })),
            )
            .child(div().flex_1())
            .child(
                secondary_button("logs-reload", "Reload")
                    .on_click(cx.listener(|this, _, _, cx| this.load_logs(cx))),
            );
        inspector
            .flush()
            .child(toolbar)
            .children(status.map(|s| div().px(theme::SPACE_20).pt(theme::SPACE_8).child(s)))
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_exec(&self, inspector: Inspector, cx: &mut Context<Self>) -> AnyElement {
        let result = match (&self.detail.exec, &self.detail.exec_error) {
            (_, Some(e)) => ui::v_flex()
                .p(theme::SPACE_20)
                .child(div().text_color(theme::DANGER).child(e.clone()))
                .into_any_element(),
            (Some(out), None) => {
                let code = match (out.exit_code, out.timed_out) {
                    (_, true) => "timed out".to_owned(),
                    (Some(code), false) => format!("exit {code}"),
                    (None, false) => "no exit code".to_owned(),
                };
                let ok = out.exit_code == Some(0);
                let mut notes = vec![
                    format!("{}/{}", out.pod, out.container),
                    out.command.clone(),
                ];
                if out.truncated {
                    notes.push("output cut at 64 KiB".to_owned());
                }
                if out.masked > 0 {
                    notes.push(format!("{} masked", model::plural(out.masked, "value")));
                }
                let mut text = out.stdout.clone();
                if !out.stderr.is_empty() {
                    text = format!("{text}\n--- stderr ---\n{}", out.stderr);
                }
                ui::v_flex()
                    .size_full()
                    .child(
                        ui::h_flex()
                            .gap(theme::SPACE_8)
                            .px(theme::SPACE_20)
                            .py(theme::SPACE_8)
                            .child(chip::state_chip(
                                if ok { Tone::Success } else { Tone::Danger },
                                code,
                            ))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_caption()
                                    .child(notes.join(" · ")),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .child(CodeView::new("exec-out", text)),
                    )
                    .into_any_element()
            }
            (None, None) => EmptyState::new("Run one command in the container.")
                .icon(IconName::SquareTerminal)
                .detail(
                    "No shell and no terminal: its output and exit code come back here. Secret \
                     values in the output are masked.",
                )
                .into_any_element(),
        };
        let toolbar = Self::toolbar()
            .children(self.container_picker(cx))
            .child(
                div()
                    .flex_1()
                    .min_w(px(160.))
                    .child(Input::new(&self.command).small()),
            )
            .child(
                primary_button(
                    "exec-run",
                    if self.detail.exec_running {
                        "Running…"
                    } else {
                        "Run"
                    },
                )
                .when(self.detail.exec_running, |b| b.opacity(0.5))
                .when(!self.detail.exec_running, |b| {
                    b.on_click(cx.listener(|this, _, window, cx| this.run_exec(window, cx)))
                }),
            );
        inspector
            .flush()
            .child(toolbar)
            .child(div().flex_1().min_h_0().child(result))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_keep_the_newest_lines() {
        assert_eq!(last_lines("a\nb\nc", 2), ("b\nc".to_owned(), 1));
        assert_eq!(last_lines("a", 2), ("a".to_owned(), 0));
        let columns = vec!["NAME".to_owned(), "AGE".to_owned()];
        let row = vec!["x".to_owned(), "3m".to_owned()];
        assert_eq!(cell(&columns, &row, "AGE"), "3m");
        assert_eq!(cell(&columns, &row, "TYPE"), "");
    }
}
