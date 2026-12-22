//! The selected object's detail: its YAML (Secret values masked by
//! `resource.get`) and events, its logs (`log.read`: container, tail,
//! since, previous, follow by polling), a command run in it (`pod.exec`,
//! not a terminal), and a Secret's values after the user confirms
//! (`resource.reveal`, user-only).

use std::time::Instant;

use capstan_core::{
    actions::{GetOutput, LogOutput, RevealOutput, TableOutput},
    pod_actions::ExecOutput,
};
use gpui::{Context, Window};
use serde_json::{Value, json};

use super::{CapstanApp, Tab, error_text};
use crate::{
    model,
    ui::{self, NoticeKind},
};

impl CapstanApp {
    /// The `context` and `namespace` of a call about the picked object.
    fn on_picked(&self) -> Option<(Value, model::Picked)> {
        let picked = self.picked.clone()?;
        let mut on = json!({ "context": self.context.clone()? });
        if let Some(ns) = &picked.namespace {
            on["namespace"] = json!(ns);
        }
        Some((on, picked))
    }

    /// Reads the picked object: YAML with its events, and JSON. `fresh`:
    /// another object than the one shown (its logs, output and revealed
    /// values go).
    pub(crate) fn load_detail(&mut self, fresh: bool, cx: &mut Context<Self>) {
        let Some((on, picked)) = self.on_picked() else {
            return;
        };
        if fresh {
            self.detail = super::Detail {
                seq: self.detail.seq + 1,
                ..super::Detail::default()
            };
        }
        self.detail.loading = true;
        let seq = self.detail.seq;
        let mut yaml_in = on.clone();
        yaml_in["kind"] = json!(picked.kind.arg);
        yaml_in["name"] = json!(picked.name);
        yaml_in["events"] = json!(true);
        let mut json_in = yaml_in.clone();
        json_in["events"] = json!(false);
        json_in["format"] = json!("json");
        let yaml = self.api.call::<GetOutput>("resource.get", yaml_in);
        let object = self.api.call::<GetOutput>("resource.get", json_in);
        let task = cx.spawn(async move |this, cx| {
            let (yaml, object) = futures::join!(yaml, object);
            this.update(cx, |this, cx| {
                if this.detail.seq != seq {
                    return;
                }
                this.detail.loading = false;
                match yaml {
                    Ok(out) => {
                        this.detail.yaml = out.yaml;
                        this.detail.events = out.events;
                        this.detail.error = None;
                    }
                    Err(e) => this.detail.error = Some(error_text(&e)),
                }
                if let Ok(out) = object {
                    let containers = out
                        .object
                        .as_ref()
                        .map(model::containers)
                        .unwrap_or_default();
                    if this
                        .detail
                        .container
                        .as_ref()
                        .is_none_or(|c| !containers.contains(c))
                    {
                        this.detail.container = None;
                    }
                    this.detail.object = out.object;
                    this.load_pods(cx);
                }
                if this.tab == Tab::Logs {
                    this.load_logs(cx);
                }
                cx.notify();
            })
            .ok();
        });
        self.push(task);
    }

    /// The pods a picked workload or Service runs on, by its selector.
    fn load_pods(&mut self, cx: &mut Context<Self>) {
        let Some((mut input, picked)) = self.on_picked() else {
            return;
        };
        let Some(selector) = self
            .detail
            .object
            .as_ref()
            .and_then(|o| model::pod_selector(picked.kind.kind, o))
        else {
            return;
        };
        input["kind"] = json!("pods");
        input["selector"] = json!(selector);
        input["limit"] = json!(50);
        let seq = self.detail.seq;
        let call = self.api.call::<TableOutput>("resource.list", input);
        let task = cx.spawn(async move |this, cx| {
            let Ok(pods) = call.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if this.detail.seq == seq {
                    this.detail.pods = Some(pods);
                    cx.notify();
                }
            })
            .ok();
        });
        self.push(task);
    }

    pub(crate) fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        if tab == Tab::Logs && self.detail.logs.is_none() {
            self.load_logs(cx);
        }
        cx.notify();
    }

    /// The containers of the picked object (a pod's, or its template's).
    pub(crate) fn containers(&self) -> Vec<String> {
        self.detail
            .object
            .as_ref()
            .map(model::containers)
            .unwrap_or_default()
    }

    pub(crate) fn set_container(&mut self, container: Option<String>, cx: &mut Context<Self>) {
        self.detail.container = container;
        self.detail.logs = None;
        if self.tab == Tab::Logs {
            self.load_logs(cx);
        }
        cx.notify();
    }

    pub(crate) fn set_previous(&mut self, previous: bool, cx: &mut Context<Self>) {
        self.previous = previous;
        self.load_logs(cx);
        cx.notify();
    }

    /// Reads the logs (`log.read`) with the panel's container, tail, since
    /// and previous.
    pub(crate) fn load_logs(&mut self, cx: &mut Context<Self>) {
        let Some((mut input, picked)) = self.on_picked() else {
            return;
        };
        if !model::verbs(picked.kind.kind).logs {
            return;
        }
        input["name"] = json!(model::pod_target(&picked));
        if let Some(container) = &self.detail.container {
            input["container"] = json!(container);
        }
        let tail = self.tail.read(cx).value().trim().to_owned();
        if !tail.is_empty() {
            match tail.parse::<u32>() {
                Ok(n) => input["tail"] = json!(n),
                Err(_) => {
                    self.detail.logs_error = Some(format!("tail {tail:?}: a number of lines"));
                    cx.notify();
                    return;
                }
            }
        }
        let since = self.since.read(cx).value().trim().to_owned();
        if !since.is_empty() {
            input["since"] = json!(since);
        }
        if self.previous {
            input["previous"] = json!(true);
        }
        let seq = self.detail.seq;
        self.detail.logs_loading = true;
        self.last_follow = Instant::now();
        let call = self.api.call::<LogOutput>("log.read", input);
        let task = cx.spawn(async move |this, cx| {
            let result = call.await;
            this.update(cx, |this, cx| {
                if this.detail.seq != seq {
                    return;
                }
                this.detail.logs_loading = false;
                match result {
                    Ok(out) => {
                        this.detail.logs = Some(out);
                        this.detail.logs_error = None;
                    }
                    Err(e) => {
                        this.detail.logs_error = Some(error_text(&e));
                        // An approval refused or a pod gone: stop polling.
                        this.follow = false;
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.push(task);
    }

    /// Runs the command box's line in the picked pod (`pod.exec`): no
    /// shell, no terminal; stdout, stderr and the exit code come back.
    pub(crate) fn run_exec(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((mut input, picked)) = self.on_picked() else {
            return;
        };
        let line = self.command.read(cx).value().to_string();
        let command = match model::split_command(&line) {
            Ok(words) => words,
            Err(e) => {
                self.detail.exec_error = Some(e);
                cx.notify();
                return;
            }
        };
        input["name"] = json!(model::pod_target(&picked));
        input["command"] = json!(command);
        if let Some(container) = &self.detail.container {
            input["container"] = json!(container);
        }
        let seq = self.detail.seq;
        self.detail.exec_running = true;
        self.detail.exec_error = None;
        let call = self.api.call::<ExecOutput>("pod.exec", input);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            this.update(cx, |this, cx| {
                if this.detail.seq != seq {
                    return;
                }
                this.detail.exec_running = false;
                match result {
                    Ok(out) => this.detail.exec = Some(out),
                    Err(e) => this.detail.exec_error = Some(error_text(&e)),
                }
                cx.notify();
            })
            .ok();
        });
        self.push(task);
        cx.notify();
    }

    /// Asks, then shows the picked Secret's values (`resource.reveal`).
    /// They stay in this window only until the selection changes.
    pub(crate) fn reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, picked)) = self.on_picked() else {
            return;
        };
        let context = self.context.clone().unwrap_or_default();
        let owner = cx.weak_entity();
        ui::open_confirm_dialog(
            "Reveal Secret values".into(),
            format!(
                "Show the values of {}? They are drawn in this window, in clear, until you \
                 pick another object. Agents can never do this.",
                picked.place(&context)
            )
            .into(),
            "Reveal".into(),
            std::rc::Rc::new(move |window, cx| {
                owner
                    .update(cx, |this, cx| this.reveal_confirmed(window, cx))
                    .ok();
            }),
            window,
            cx,
        );
    }

    pub(crate) fn reveal_confirmed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((mut input, picked)) = self.on_picked() else {
            return;
        };
        input["name"] = json!(picked.name);
        let seq = self.detail.seq;
        let call = self.api.call::<RevealOutput>("resource.reveal", input);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            this.update_in(cx, |this, window, cx| {
                if this.detail.seq != seq {
                    return;
                }
                match result {
                    Ok(out) => this.detail.revealed = Some(out),
                    Err(e) => this.notify(
                        NoticeKind::Error,
                        format!("resource.reveal: {}", error_text(&e)),
                        window,
                        cx,
                    ),
                }
                cx.notify();
            })
            .ok();
        });
        self.push(task);
    }

    pub(crate) fn hide_revealed(&mut self, cx: &mut Context<Self>) {
        self.detail.revealed = None;
        cx.notify();
    }
}
