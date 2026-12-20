//! Capstan's settings: the kernel's frame (where actions run, the policy
//! file and audit log) plus what only Capstan has: the kubeconfig files
//! read, capstan.toml, the protected namespaces, and the contexts' tags,
//! each with an "Untag" (user-only: `context.tag` refuses agents).

use std::rc::Rc;

use capstan_core::actions::{ContextListOutput, ContextRow};
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Task, Window, div, px,
};
use serde_json::json;
use windlass_ui::settings::{Settings, SettingsSection};

pub use windlass_ui::settings::SettingsEvent;

use crate::{
    api::Api,
    model::Badge,
    ui::{
        self, ActiveTheme as _, Button, ButtonVariants as _, Disableable as _, NoticeKind,
        Sizable as _,
    },
};

/// The kernel's frame.
pub type Frame = Settings<capstan_core::Event>;

/// What the Capstan part tells the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CapstanSettingsEvent {
    /// A context's tags changed: re-read the contexts.
    Retagged(String),
}

/// The settings view: the frame, then the context tags.
pub struct CapstanSettings {
    api: Api,
    pub(crate) frame: Entity<Frame>,
    contexts: Vec<ContextRow>,
    tasks: Vec<Task<()>>,
}

impl EventEmitter<CapstanSettingsEvent> for CapstanSettings {}

impl Focusable for CapstanSettings {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.frame.read(cx).focus_handle(cx)
    }
}

impl CapstanSettings {
    /// The view, from what `context.list` said (`list`) and the context
    /// shown (`current`).
    pub fn new(
        api: Api,
        list: Option<&ContextListOutput>,
        current: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Self {
        let contexts = list.map(|l| l.contexts.clone()).unwrap_or_default();
        let kubeconfig = list
            .map(|l| l.kubeconfig.join(", "))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "none".to_owned());
        let config = list
            .and_then(|l| l.config.clone())
            .or_else(|| capstan_core::config_path().map(|p| p.display().to_string()))
            .unwrap_or_else(|| "none".to_owned());
        let protected = current
            .and_then(|name| contexts.iter().find(|c| c.name == name))
            .map(|c| c.protected_namespaces.join(", "))
            .unwrap_or_else(|| "kube-system, kube-public, kube-node-lease".to_owned());
        let mut kube = SettingsSection::new("Kubernetes")
            .row("Kubeconfig", kubeconfig)
            .row("capstan.toml", config)
            .row(
                match current {
                    Some(c) => format!("Protected in {c}"),
                    None => "Protected namespaces".to_owned(),
                },
                protected,
            )
            .note(
                "Agents never change anything in a protected namespace. Tags and protected \
                 namespaces live in capstan.toml, bound to where each context points.",
            );
        if let Some(error) = list.and_then(|l| l.config_error.clone()) {
            kube = kube.row("capstan.toml error", error);
        }
        let frame_api = api.clone();
        let frame = cx.new(|cx| {
            Settings::new(frame_api, cx)
                .path("App settings", crate::config::path())
                .section(kube)
        });
        Self {
            api,
            frame,
            contexts,
            tasks: Vec::new(),
        }
    }

    /// Asks, then clears `context`'s tags (`context.tag` with `[]`).
    fn untag(&mut self, context: String, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let row = self.contexts.iter().find(|c| c.name == context);
        let looks_prod = row.is_some_and(|r| {
            r.name.to_ascii_lowercase().contains("prod")
                || r.server.to_ascii_lowercase().contains("prod")
        });
        let message = if looks_prod {
            format!(
                "Clear {context}'s tags? Its name or server says prod, and an empty tag list \
                 marks it as not prod: changes on it would stop asking every time."
            )
        } else {
            format!("Clear {context}'s tags? Prod comes from tags and names alone after this.")
        };
        ui::open_confirm_dialog(
            "Untag context".into(),
            message.into(),
            "Untag".into(),
            Rc::new(move |window, cx| {
                let context = context.clone();
                owner
                    .update(cx, |this, cx| this.set_tags(context, window, cx))
                    .ok();
            }),
            window,
            cx,
        );
    }

    fn set_tags(&mut self, context: String, window: &mut Window, cx: &mut Context<Self>) {
        let call = self.api.call::<ContextRow>(
            "context.tag",
            json!({ "context": context, "tags": Vec::<String>::new() }),
        );
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(row) => {
                    if let Some(old) = this.contexts.iter_mut().find(|c| c.name == row.name) {
                        *old = row;
                    }
                    cx.emit(CapstanSettingsEvent::Retagged(context.clone()));
                    ui::notify(
                        window,
                        NoticeKind::Success,
                        format!("Cleared {context}'s tags"),
                        cx,
                    );
                    cx.notify();
                }
                Err(e) => ui::notify(
                    window,
                    NoticeKind::Error,
                    format!("context.tag: {}", e.message),
                    cx,
                ),
            })
            .ok();
        });
        self.tasks.retain(|t| !t.is_ready());
        self.tasks.push(task);
    }
}

impl Render for CapstanSettings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let (danger, warning) = (theme.danger, theme.warning);
        let rows = self.contexts.iter().map(|row| {
            let badge = Badge::of(row);
            let tags = if row.tags.is_empty() {
                "no tags".to_owned()
            } else {
                row.tags.join(", ")
            };
            let name = row.name.clone();
            ui::h_flex()
                .gap_3()
                .text_sm()
                .child(
                    div()
                        .w(px(150.))
                        .flex_none()
                        .truncate()
                        .child(row.name.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(match badge {
                            Badge::Prod => danger,
                            Badge::LooksProd => warning,
                            Badge::None => muted,
                        })
                        .child(match badge.label() {
                            Some(label) => format!("{tags} · {label}"),
                            None => tags,
                        }),
                )
                .child(
                    Button::new(SharedString::from(format!("untag-{name}")))
                        .xsmall()
                        .ghost()
                        .label("Untag")
                        .disabled(row.tags.is_empty())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.untag(name.clone(), window, cx);
                        })),
                )
        });
        ui::v_flex().w_full().child(self.frame.clone()).child(
            ui::v_flex()
                .px_4()
                .pb_4()
                .gap_1p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("Context tags"),
                )
                .children(rows)
                .child(div().text_xs().text_color(muted).child(
                    "Tag a context from the context picker (⌘⇧K). Tagging and untagging \
                         are for you only: agents and MCP clients are always refused.",
                )),
        )
    }
}
