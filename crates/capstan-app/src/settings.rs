//! Capstan's settings, in the kernel's frame: where actions run (with the
//! daemon / embedded switch) and the files (policy, audit log, plus
//! Capstan's: the app's settings, capstan.toml, the kubeconfig files),
//! then Capstan's own sections: General (auto-refresh) and Contexts (each
//! context's tags, with Tag… and Untag, and the protected namespaces).
//! Tagging is user-only: `context.tag` refuses agents.

use std::{path::PathBuf, rc::Rc};

use capstan_core::actions::ContextRow;
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, div, px,
};
use serde_json::json;
use windlass_ui::{
    button::{danger_button, secondary_button},
    chip::{self, Tone},
    settings::{Settings, SettingsSection},
    theme::{self, TextScale as _},
};

pub use windlass_ui::settings::SettingsEvent;

use crate::{
    api::Api,
    app::CapstanApp,
    model::Badge,
    ui::{self, NoticeKind},
};

/// The kernel's frame.
pub type Frame = Settings<capstan_core::Event>;

/// What the contexts section tells the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextTagsEvent {
    /// A context's tags changed: re-read the contexts.
    Retagged(String),
}

/// The settings frame for the window `app` (opened with
/// [`windlass_ui::settings::open_dialog`]).
pub fn frame(app: &CapstanApp, cx: &mut Context<CapstanApp>) -> Entity<Frame> {
    let list = app.list.as_ref();
    let contexts = list.map(|l| l.contexts.clone()).unwrap_or_default();
    let config = list
        .and_then(|l| l.config.clone())
        .map(PathBuf::from)
        .or_else(capstan_core::config_path);
    let kubeconfig: Vec<PathBuf> = list
        .map(|l| l.kubeconfig.iter().map(PathBuf::from).collect())
        .unwrap_or_default();
    let protected = app
        .context_row()
        .map(|c| c.protected_namespaces.join(", "))
        .unwrap_or_else(|| "kube-system, kube-public, kube-node-lease".to_owned());

    let tags = cx.new(|_| ContextTags::new(app.api.clone(), contexts));
    cx.subscribe(&tags, |app, _, event: &ContextTagsEvent, cx| {
        let ContextTagsEvent::Retagged(_) = event;
        app.load_contexts(cx);
    })
    .detach();

    let owner = cx.weak_entity();
    let general = SettingsSection::new("General")
        .description("How the window keeps its lists current.")
        .control(
            "Auto-refresh",
            Some(
                format!(
                    "Re-read the list shown every {}s while the window is visible.",
                    app.refresh_secs()
                )
                .into(),
            ),
            move |_, cx| {
                let on = owner
                    .upgrade()
                    .is_some_and(|app| app.read(cx).auto_refresh.is_some());
                let owner = owner.clone();
                ui::Switch::new("auto-refresh")
                    .checked(on)
                    .on_click(move |_, window, cx| {
                        owner
                            .update(cx, |app, cx| {
                                app.toggle_auto_refresh(
                                    &crate::actions::ToggleAutoRefresh,
                                    window,
                                    cx,
                                );
                            })
                            .ok();
                        window.refresh();
                    })
            },
        )
        .note("The interval is `refresh_secs` in the app's settings file (Files).");
    let mut contexts_section = SettingsSection::new("Contexts")
        .description(
            "Tags and protected namespaces live in capstan.toml, bound to where each context \
             points. `prod` makes every change ask, every time.",
        )
        .described_row(
            match app.context.as_deref() {
                Some(c) => format!("Protected in {c}"),
                None => "Protected namespaces".to_owned(),
            },
            "Agents never change anything in these.",
            protected,
        );
    if let Some(error) = list.and_then(|l| l.config_error.clone()) {
        contexts_section = contexts_section.described_row(
            "capstan.toml",
            "Can't be used: every context is prod.",
            error,
        );
    }
    let contexts_section = contexts_section.body(tags);

    let api = app.api.clone();
    cx.new(move |cx| {
        let mut frame = Settings::new(api, cx)
            .path("App settings", crate::config::path())
            .path("capstan.toml", config);
        if kubeconfig.is_empty() {
            frame = frame.path("Kubeconfig", None);
        }
        for (ix, file) in kubeconfig.into_iter().enumerate() {
            frame = frame.path(
                if ix == 0 {
                    "Kubeconfig".to_owned()
                } else {
                    format!("Kubeconfig {}", ix + 1)
                },
                Some(file),
            );
        }
        frame.section(general).section(contexts_section)
    })
}

/// The contexts section's list: each context, its prod mark and tags,
/// Tag… and Untag.
pub struct ContextTags {
    api: Api,
    contexts: Vec<ContextRow>,
    tasks: Vec<Task<()>>,
}

impl EventEmitter<ContextTagsEvent> for ContextTags {}

impl ContextTags {
    pub fn new(api: Api, contexts: Vec<ContextRow>) -> Self {
        Self {
            api,
            contexts,
            tasks: Vec::new(),
        }
    }

    /// Asks for `context`'s tags (comma-separated), then writes them.
    fn tag(&mut self, context: String, window: &mut Window, cx: &mut Context<Self>) {
        let current = self
            .contexts
            .iter()
            .find(|c| c.name == context)
            .map(|c| c.tags.join(", "))
            .unwrap_or_default();
        let input = ui::text_input("prod, team-a", current, window, cx);
        let owner = cx.weak_entity();
        ui::open_text_dialog(
            format!("Tag {context}").into(),
            "Comma-separated. `prod` (or `production`) makes every change ask every time and \
             forbids agents to delete."
                .into(),
            "Save tags".into(),
            input,
            Rc::new(move |text, window, cx| {
                let tags: Vec<String> = text
                    .split(',')
                    .map(|t| t.trim().to_owned())
                    .filter(|t| !t.is_empty())
                    .collect();
                let context = context.clone();
                owner
                    .update(cx, |this, cx| this.set_tags(context, tags, window, cx))
                    .ok();
            }),
            window,
            cx,
        );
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
                    .update(cx, |this, cx| {
                        this.set_tags(context, Vec::new(), window, cx)
                    })
                    .ok();
            }),
            window,
            cx,
        );
    }

    fn set_tags(
        &mut self,
        context: String,
        tags: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let call = self
            .api
            .call::<ContextRow>("context.tag", json!({ "context": context, "tags": tags }));
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(row) => {
                    let message = if row.tags.is_empty() {
                        format!("Cleared {}'s tags", row.name)
                    } else {
                        format!("Tagged {}: {}", row.name, row.tags.join(", "))
                    };
                    if let Some(old) = this.contexts.iter_mut().find(|c| c.name == row.name) {
                        *old = row;
                    }
                    cx.emit(ContextTagsEvent::Retagged(context.clone()));
                    ui::notify(window, NoticeKind::Success, message, cx);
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

impl Render for ContextTags {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.contexts.iter().map(|row| {
            let badge = Badge::of(row);
            let (tag_name, untag_name) = (row.name.clone(), row.name.clone());
            let marks = ui::h_flex()
                .gap(theme::SPACE_4)
                .flex_wrap()
                .children(badge.label().map(|label| match badge {
                    Badge::Prod => chip::prod_chip(),
                    _ => chip::state_chip(Tone::Danger, label),
                }))
                .children(
                    row.tags
                        .iter()
                        .filter(|t| {
                            !(badge == Badge::Prod
                                && (t.eq_ignore_ascii_case("prod")
                                    || t.eq_ignore_ascii_case("production")))
                        })
                        .map(|t| chip::tag(t.clone())),
                )
                .when_empty_tags(row.tags.is_empty() && badge == Badge::None);
            ui::h_flex()
                .w_full()
                .min_h(px(44.))
                .gap(theme::SPACE_12)
                .border_t_1()
                .border_color(theme::HAIRLINE_SOFT)
                .child(
                    div()
                        .w(px(200.))
                        .flex_none()
                        .text_mono()
                        .truncate()
                        .child(row.name.clone()),
                )
                .child(div().flex_1().min_w_0().child(marks))
                .child(
                    secondary_button(SharedString::from(format!("tag-{}", row.name)), "Tag…")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.tag(tag_name.clone(), window, cx);
                        })),
                )
                .child(if row.tags.is_empty() {
                    secondary_button(SharedString::from(format!("untag-{}", row.name)), "Untag")
                        .opacity(0.4)
                } else {
                    danger_button(SharedString::from(format!("untag-{}", row.name)), "Untag")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.untag(untag_name.clone(), window, cx);
                        }))
                })
        });
        ui::v_flex()
            .w_full()
            .child(
                div()
                    .pb(theme::SPACE_8)
                    .child(windlass_ui::caption::section_label("Context tags")),
            )
            .children(rows)
            .child(
                div()
                    .pt(theme::SPACE_12)
                    .border_t_1()
                    .border_color(theme::HAIRLINE_SOFT)
                    .text_caption()
                    .child(
                        "Tagging and untagging are for you only: agents and MCP clients are \
                         always refused.",
                    ),
            )
    }
}

/// "no tags" when a context has none.
trait EmptyTags {
    fn when_empty_tags(self, empty: bool) -> Self;
}

impl EmptyTags for gpui::Div {
    fn when_empty_tags(self, empty: bool) -> Self {
        if empty {
            self.child(div().text_caption().child("no tags"))
        } else {
            self
        }
    }
}
