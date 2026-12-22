//! The SQL editor: the code editor, the connection it runs on, and what
//! running would do (the statement's classification) before it runs.
//! Cmd-Enter and Cmd-E are the app's; the editor reports them.

use gpui::{
    Context, Entity, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use windlass_ui::{
    button::{ghost_button, primary_button, secondary_button},
    caption::caption,
    chip::{kbd, kbd_on_accent, prod_chip},
    theme::{self, TextScale as _},
};

use crate::{
    actions::{ExplainStatement, RunStatement, SaveQuery},
    model::{self, Preview},
    sidebar::ActiveConnection,
    ui::{self, EditorState, Icon, IconName, InputEvent, Sizable as _},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorEvent {
    /// Cmd-Enter in the editor.
    Run,
}

pub struct SqlEditor {
    pub(crate) editor: Entity<EditorState>,
    pub(crate) connection: Option<ActiveConnection>,
    /// The saved query open in the editor, saved back under its name.
    pub(crate) saved_as: Option<String>,
    preview: Option<Preview>,
    _subscription: Subscription,
}

impl EventEmitter<EditorEvent> for SqlEditor {}

impl SqlEditor {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = ui::sql_editor("", window, cx);
        let subscription = cx.subscribe(&editor, |this, _, event: &InputEvent, cx| match event {
            InputEvent::PressEnter {
                secondary: true, ..
            } => cx.emit(EditorEvent::Run),
            InputEvent::Change => this.update_preview(cx),
            _ => {}
        });
        Self {
            editor,
            connection: None,
            saved_as: None,
            preview: None,
            _subscription: subscription,
        }
    }

    /// The SQL Cmd-Enter runs: the selection, or the statement under the
    /// cursor.
    pub fn statement(&self, cx: &gpui::App) -> String {
        let (text, cursor, selection) = ui::editor_text(&self.editor, cx);
        model::statement_at(&text, cursor, selection)
    }

    /// The whole text.
    pub fn text(&self, cx: &gpui::App) -> String {
        ui::editor_text(&self.editor, cx).0
    }

    pub fn set_text(
        &mut self,
        text: String,
        saved_as: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        ui::set_editor_text(&self.editor, text, window, cx);
        self.saved_as = saved_as;
        self.update_preview(cx);
    }

    pub fn set_connection(&mut self, connection: ActiveConnection, cx: &mut Context<Self>) {
        self.connection = Some(connection);
        self.update_preview(cx);
    }

    #[cfg(test)]
    pub fn preview(&self) -> Option<&Preview> {
        self.preview.as_ref()
    }

    fn update_preview(&mut self, cx: &mut Context<Self>) {
        self.preview = self
            .connection
            .as_ref()
            .and_then(|c| Preview::of(c.engine, &self.statement(cx)));
        cx.notify();
    }
}

/// The keys bound to `action`, or `fallback` (the bindings are the app's,
/// so a window without them still shows the hint).
fn keys(action: &dyn gpui::Action, fallback: &str, window: &Window) -> String {
    ui::binding_label(action, Some(crate::actions::APP_CONTEXT), window)
        .unwrap_or_else(|| fallback.to_owned())
}

impl Render for SqlEditor {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let preview = self.preview.clone();
        let saved = self
            .saved_as
            .as_ref()
            .map(|name| format!("queries/{name}.sql"));
        let has_connection = self.connection.is_some();
        let title = match &self.connection {
            Some(c) => ui::h_flex()
                .gap(theme::SPACE_8)
                .min_w_0()
                .child(
                    div()
                        .text_emphasis()
                        .text_color(theme::TEXT)
                        .truncate()
                        .child(c.name.clone()),
                )
                .child(caption(c.engine.as_str()))
                .when(c.prod, |el| el.child(prod_chip())),
            None => ui::h_flex()
                .gap(theme::SPACE_8)
                .child(
                    div()
                        .text_emphasis()
                        .text_color(theme::TEXT_2)
                        .child("No connection"),
                )
                .child(caption("pick one in the tree")),
        };
        let kind = preview.map(|p| {
            let color = if p.parse_error.is_some() {
                theme::DANGER
            } else if p.writes() {
                theme::ACCENT
            } else {
                theme::TEXT_3
            };
            div()
                .id("statement-kind")
                .text_caption()
                .text_color(color)
                .whitespace_nowrap()
                .child(p.label())
        });
        let run = primary_button("run", "Run")
            .child(kbd_on_accent(keys(&RunStatement, "⌘↵", window)))
            .when(!has_connection, |el| el.opacity(0.5))
            .on_click(move |_, window, cx| {
                if has_connection {
                    window.dispatch_action(Box::new(RunStatement), cx);
                }
            });
        ui::v_flex()
            .size_full()
            .bg(theme::BG)
            .child(
                ui::h_flex()
                    .h(px(48.))
                    .px(theme::SPACE_16)
                    .gap(theme::SPACE_12)
                    .flex_none()
                    .border_b_1()
                    .border_color(theme::HAIRLINE)
                    .text_body()
                    .child(title)
                    .children(saved.map(|s| {
                        ui::h_flex()
                            .gap(theme::SPACE_4)
                            .min_w_0()
                            .child(
                                Icon::new(IconName::FileText)
                                    .xsmall()
                                    .text_color(theme::TEXT_3),
                            )
                            .child(caption(s))
                    }))
                    .child(div().flex_1())
                    .children(kind)
                    .child(
                        secondary_button("explain", "Explain")
                            .child(kbd(keys(&ExplainStatement, "⌘E", window)))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(ExplainStatement), cx)
                            }),
                    )
                    .child(
                        ghost_button("save", "Save")
                            .child(kbd(keys(&SaveQuery, "⌘S", window)))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(SaveQuery), cx)
                            }),
                    )
                    .child(run),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(ui::Editor::new(&self.editor).h(gpui::relative(1.))),
            )
    }
}
