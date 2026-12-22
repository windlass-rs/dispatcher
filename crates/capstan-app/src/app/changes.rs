//! What the window changes, each after a confirm dialog that says what
//! will happen: scale (`replicas 3 → 5`), restart, undo (the revision),
//! delete (the object's name typed on a prod context), port forwards
//! (start, stop), context tags, and apply (a dry-run diff first, then the
//! same diff in the confirm dialog). Every change is one action; the
//! user's own calls don't ask again (they are the user's).

use std::rc::Rc;

use capstan_core::{
    actions::{ApplyOutput, ContextRow, DeleteOutput, RestartOutput, ScaleOutput, UndoOutput},
    pod_actions::{ForwardOutput, PortStopOutput},
};
use gpui::{Context, Window};
use serde_json::{Value, json};

use super::{CapstanApp, error_text};
use crate::{
    model,
    ui::{self, NoticeKind},
};

impl CapstanApp {
    /// `{context, namespace}` of the picked object, its label and place.
    fn target(&self) -> Option<(Value, model::Picked, String)> {
        let picked = self.picked.clone()?;
        let context = self.context.clone()?;
        let mut on = json!({ "context": context });
        if let Some(ns) = &picked.namespace {
            on["namespace"] = json!(ns);
        }
        let place = picked.place(&context);
        Some((on, picked, place))
    }

    /// Runs a change, then notifies, re-reads the table and the object, and
    /// calls `after` with the output.
    fn change<T: serde::de::DeserializeOwned + Send + 'static>(
        &mut self,
        action: &'static str,
        input: Value,
        message: impl Fn(&T) -> String + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let call = self.api.call::<T>(action, input);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(out) => {
                    this.notify(NoticeKind::Success, message(&out), window, cx);
                    this.load_table(cx);
                    if this.picked.is_some() {
                        this.load_detail(false, cx);
                    }
                    this.load_forwards(cx);
                }
                Err(e) => this.notify(
                    NoticeKind::Error,
                    format!("{action}: {}", error_text(&e)),
                    window,
                    cx,
                ),
            })
            .ok();
        });
        self.push(task);
    }

    // ---- Scale, restart, undo, delete --------------------------------------

    /// Asks for the replicas (starting at the current count), then
    /// confirms `replicas 3 → 5`.
    pub(crate) fn scale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, picked, place)) = self.target() else {
            return;
        };
        let current = self.detail.object.as_ref().map_or(1, model::replicas);
        let input = ui::text_input("replicas", current.to_string(), window, cx);
        let owner = cx.weak_entity();
        ui::open_text_dialog(
            format!("Scale {}", picked.label()).into(),
            format!("Replicas for {place} (now {current}).").into(),
            "Next…".into(),
            input,
            Rc::new(move |text, window, cx| {
                owner
                    .update(cx, |this, cx| match text.parse::<u32>() {
                        Ok(to) => this.confirm_scale(current, to, window, cx),
                        Err(_) => this.notify(
                            NoticeKind::Error,
                            format!("{text:?} is not a number of replicas"),
                            window,
                            cx,
                        ),
                    })
                    .ok();
            }),
            window,
            cx,
        );
    }

    fn confirm_scale(&mut self, from: i64, to: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, picked, place)) = self.target() else {
            return;
        };
        let owner = cx.weak_entity();
        ui::open_confirm_dialog(
            format!("Scale {}", picked.label()).into(),
            format!("{place}: {}.", model::scale_summary(from, to)).into(),
            "Scale".into(),
            Rc::new(move |window, cx| {
                owner
                    .update(cx, |this, cx| this.scale_confirmed(to, window, cx))
                    .ok();
            }),
            window,
            cx,
        );
    }

    pub(crate) fn scale_confirmed(&mut self, to: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some((mut input, picked, _)) = self.target() else {
            return;
        };
        input["kind"] = json!(picked.kind.arg);
        input["name"] = json!(picked.name);
        input["replicas"] = json!(to);
        self.change(
            "workload.scale",
            input,
            |out: &ScaleOutput| {
                format!(
                    "Scaled {}/{}: replicas {} → {}",
                    out.kind.to_ascii_lowercase(),
                    out.name,
                    out.from,
                    out.to
                )
            },
            window,
            cx,
        );
    }

    pub(crate) fn restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((mut input, picked, place)) = self.target() else {
            return;
        };
        input["kind"] = json!(picked.kind.arg);
        input["name"] = json!(picked.name);
        let owner = cx.weak_entity();
        ui::open_confirm_dialog(
            format!("Restart {}", picked.label()).into(),
            format!("Rollout restart of {place}: new pods replace the old ones.").into(),
            "Restart".into(),
            Rc::new(move |window, cx| {
                let input = input.clone();
                owner
                    .update(cx, |this, cx| {
                        this.change(
                            "workload.restart",
                            input,
                            |out: &RestartOutput| {
                                format!("Restarted {}/{}", out.kind.to_ascii_lowercase(), out.name)
                            },
                            window,
                            cx,
                        );
                    })
                    .ok();
            }),
            window,
            cx,
        );
    }

    pub(crate) fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((mut input, picked, place)) = self.target() else {
            return;
        };
        input["name"] = json!(picked.name);
        let revision = self.detail.object.as_ref().and_then(model::revision);
        let owner = cx.weak_entity();
        ui::open_confirm_dialog(
            format!("Undo {}", picked.label()).into(),
            match revision {
                Some(rev) => format!(
                    "Roll {place} back from revision {rev} to the one before it (its pod \
                     template, images included)."
                ),
                None => format!("Roll {place} back to its previous revision."),
            }
            .into(),
            "Roll back".into(),
            Rc::new(move |window, cx| {
                let input = input.clone();
                owner
                    .update(cx, |this, cx| {
                        this.change(
                            "rollout.undo",
                            input,
                            |out: &UndoOutput| format!("Rolled back {}: {}", out.name, out.summary),
                            window,
                            cx,
                        );
                    })
                    .ok();
            }),
            window,
            cx,
        );
    }

    /// Asks to confirm, or on a prod context to type the object's name.
    pub(crate) fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, picked, place)) = self.target() else {
            return;
        };
        let owner = cx.weak_entity();
        if model::typed_delete(self.context_row()) {
            let input = ui::text_input("the object's name", "", window, cx);
            let name = picked.name.clone();
            ui::open_text_dialog(
                format!("Delete {} on prod", picked.label()).into(),
                format!("{place} is on a prod context. Type {name} to delete it.").into(),
                "Delete".into(),
                input,
                Rc::new(move |typed, window, cx| {
                    let name = name.clone();
                    owner
                        .update(cx, |this, cx| {
                            if typed == name {
                                this.delete_confirmed(window, cx);
                            } else {
                                this.notify(
                                    NoticeKind::Warning,
                                    format!("{typed:?} is not {name:?}: nothing was deleted"),
                                    window,
                                    cx,
                                );
                            }
                        })
                        .ok();
                }),
                window,
                cx,
            );
            return;
        }
        ui::open_confirm_dialog(
            format!("Delete {}", picked.label()).into(),
            format!("Delete {place}? This can't be undone.").into(),
            "Delete".into(),
            Rc::new(move |window, cx| {
                owner
                    .update(cx, |this, cx| this.delete_confirmed(window, cx))
                    .ok();
            }),
            window,
            cx,
        );
    }

    pub(crate) fn delete_confirmed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((mut input, picked, _)) = self.target() else {
            return;
        };
        input["kind"] = json!(picked.kind.arg);
        input["name"] = json!(picked.name);
        self.change(
            "resource.delete",
            input,
            |out: &DeleteOutput| {
                format!(
                    "Deleted {} {}",
                    out.kind.to_ascii_lowercase(),
                    out.deleted.join(", ")
                )
            },
            window,
            cx,
        );
    }

    // ---- Port forwards ---------------------------------------------------

    /// Asks for the port (`auto`: the object's first), then forwards it.
    pub(crate) fn forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, picked, place)) = self.target() else {
            return;
        };
        let input = ui::text_input("port, or auto", "auto", window, cx);
        let owner = cx.weak_entity();
        ui::open_text_dialog(
            format!("Forward {}", picked.label()).into(),
            format!(
                "A local port on 127.0.0.1 to {place}. The port to reach (a Service's own \
                 port), or auto for the first one."
            )
            .into(),
            "Forward".into(),
            input,
            Rc::new(move |text, window, cx| {
                owner
                    .update(cx, |this, cx| match model::parse_port(&text) {
                        Ok(port) => this.forward_confirmed(port, window, cx),
                        Err(e) => this.notify(NoticeKind::Error, e, window, cx),
                    })
                    .ok();
            }),
            window,
            cx,
        );
    }

    pub(crate) fn forward_confirmed(
        &mut self,
        port: Option<u16>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((mut input, picked, _)) = self.target() else {
            return;
        };
        input["name"] = json!(model::pod_target(&picked));
        if let Some(port) = port {
            input["port"] = json!(port);
        }
        self.change(
            "port.forward",
            input,
            |out: &ForwardOutput| {
                if out.reused {
                    format!("Already forwarding: {}", out.forward.shown())
                } else {
                    format!(
                        "Forwarding {} → {}",
                        out.forward.shown(),
                        out.forward.target
                    )
                }
            },
            window,
            cx,
        );
    }

    pub(crate) fn stop_forward(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.change(
            "port.stop",
            json!({ "id": id }),
            |out: &PortStopOutput| match out.stopped.as_slice() {
                [one] => format!("Stopped {}", one.shown()),
                many => format!("Stopped {} forwards", many.len()),
            },
            window,
            cx,
        );
    }

    // ---- Context tags ----------------------------------------------------

    /// Asks for `context`'s tags (comma-separated), then writes them
    /// (`context.tag`, user-only).
    pub(crate) fn tag_context(
        &mut self,
        context: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self
            .list
            .as_ref()
            .and_then(|l| l.contexts.iter().find(|c| c.name == context))
            .map(|c| c.tags.join(", "))
            .unwrap_or_default();
        let input = ui::text_input("prod, team-a", current, window, cx);
        let owner = cx.weak_entity();
        ui::open_text_dialog(
            format!("Tag {context}").into(),
            "Comma-separated. `prod` (or `production`) makes every change ask every time and \
             forbids agents to delete. Bound to where the context points now; clear them in \
             Settings."
                .into(),
            "Save tags".into(),
            input,
            Rc::new(move |text, window, cx| {
                let context = context.clone();
                let tags: Vec<String> = text
                    .split(',')
                    .map(|t| t.trim().to_owned())
                    .filter(|t| !t.is_empty())
                    .collect();
                owner
                    .update(cx, |this, cx| {
                        let call = this.api.call::<ContextRow>(
                            "context.tag",
                            json!({ "context": context, "tags": tags }),
                        );
                        let task = cx.spawn_in(window, async move |this, cx| {
                            let result = call.await;
                            this.update_in(cx, |this, window, cx| match result {
                                Ok(row) => {
                                    this.load_contexts(cx);
                                    this.notify(
                                        NoticeKind::Success,
                                        format!("Tagged {}: {}", row.name, row.tags.join(", ")),
                                        window,
                                        cx,
                                    );
                                }
                                Err(e) => this.notify(
                                    NoticeKind::Error,
                                    format!("context.tag: {}", error_text(&e)),
                                    window,
                                    cx,
                                ),
                            })
                            .ok();
                        });
                        this.push(task);
                    })
                    .ok();
            }),
            window,
            cx,
        );
    }

    // ---- Apply -----------------------------------------------------------

    /// The manifest in the apply panel.
    pub(crate) fn manifest_text(&self, cx: &gpui::App) -> String {
        self.manifest.read(cx).value().to_string()
    }

    /// `{context, namespace, manifest}`; objects without a namespace go
    /// to the one the page names ([`Self::apply_namespace`]: the one shown,
    /// else the context's, else `default`).
    pub(crate) fn apply_input(&self, manifest: &str) -> Option<Value> {
        let (namespace, _) = self.apply_namespace();
        Some(json!({
            "context": self.context.clone()?,
            "namespace": namespace,
            "manifest": manifest,
        }))
    }

    /// The server-side dry run of the pasted manifest (`resource.apply`
    /// with `dry_run`): its diff, nothing changed.
    pub(crate) fn dry_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let manifest = self.manifest_text(cx);
        if manifest.trim().is_empty() {
            self.dry_run_error = Some("Paste a manifest first (YAML or JSON).".to_owned());
            cx.notify();
            return;
        }
        let Some(mut input) = self.apply_input(&manifest) else {
            return;
        };
        input["dry_run"] = json!(true);
        self.applying = true;
        let call = self.api.call::<ApplyOutput>("resource.apply", input);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            this.update(cx, |this, cx| {
                this.applying = false;
                match result {
                    Ok(out) => {
                        this.dry_run = Some((manifest, out));
                        this.dry_run_error = None;
                    }
                    Err(e) => {
                        this.dry_run = None;
                        this.dry_run_error = Some(error_text(&e));
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.push(task);
        cx.notify();
    }

    /// Whether the last dry run is of the manifest in the editor.
    pub(crate) fn dry_run_current(&self, cx: &gpui::App) -> bool {
        self.dry_run
            .as_ref()
            .is_some_and(|(manifest, _)| *manifest == self.manifest_text(cx))
    }

    /// Confirms with the dry run's summary and diff, then applies.
    pub(crate) fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dry_run_current(cx) {
            self.dry_run_error = Some("The manifest changed: run the dry run again.".to_owned());
            cx.notify();
            return;
        }
        let Some((manifest, out)) = self.dry_run.as_ref() else {
            return;
        };
        let (manifest, summary, diff) = (manifest.clone(), out.summary.clone(), out.diff.clone());
        let context = self.context.clone().unwrap_or_default();
        let prod = self.context_row().is_none_or(|c| c.prod);
        let owner = cx.weak_entity();
        ui::open_diff_confirm_dialog(
            if prod {
                format!("Apply to {context} (PROD)").into()
            } else {
                format!("Apply to {context}").into()
            },
            format!("{summary}. Server-side apply, field manager capstan.").into(),
            diff.into(),
            "Apply".into(),
            Rc::new(move |window, cx| {
                let manifest = manifest.clone();
                owner
                    .update(cx, |this, cx| this.apply_confirmed(&manifest, window, cx))
                    .ok();
            }),
            window,
            cx,
        );
    }

    pub(crate) fn apply_confirmed(
        &mut self,
        manifest: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.apply_input(manifest) else {
            return;
        };
        self.dry_run = None;
        self.change(
            "resource.apply",
            input,
            |out: &ApplyOutput| format!("Applied: {}", out.summary),
            window,
            cx,
        );
    }
}
