//! The SQL editor: the code editor, the connection it runs on, and what
//! running would do (the statement's classification) before it runs.
//! Cmd-Enter and Cmd-E are the app's; the editor reports them.

use gpui::{
    Context, Entity, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    actions::{ExplainStatement, RunStatement, SaveQuery},
    model::{self, Preview},
    sidebar::ActiveConnection,
    ui::{
        self, ActiveTheme as _, Button, ButtonVariants as _, EditorState, InputEvent, Sizable as _,
    },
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

impl Render for SqlEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let connection = match &self.connection {
            Some(c) => format!("{} · {}", c.name, c.engine.as_str()),
            None => "No connection: pick one in the tree".to_owned(),
        };
        let prod = self.connection.as_ref().is_some_and(|c| c.prod);
        let preview = self.preview.clone();
        let kind_color = match &preview {
            Some(p) if p.writes() => theme.warning,
            _ => theme.muted_foreground,
        };
        let saved = self
            .saved_as
            .as_ref()
            .map(|name| format!("queries/{name}.sql"));
        let has_connection = self.connection.is_some();
        ui::v_flex()
            .size_full()
            .child(
                ui::h_flex()
                    .h(px(34.))
                    .px_2()
                    .gap_2()
                    .flex_none()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_sm()
                    .child(div().text_color(theme.foreground).child(connection))
                    .when(prod, |el| {
                        el.child(
                            div()
                                .px_1()
                                .rounded(windlass_ui::theme::RADIUS_SM)
                                .border_1()
                                .border_color(windlass_ui::theme::DANGER_SOFT_BORDER)
                                .bg(windlass_ui::theme::DANGER_SOFT_BG)
                                .text_color(windlass_ui::theme::DANGER_SOFT_TEXT)
                                .text_xs()
                                .child("prod"),
                        )
                    })
                    .children(
                        saved.map(|s| div().text_xs().text_color(theme.muted_foreground).child(s)),
                    )
                    .child(div().flex_1())
                    .children(preview.map(|p| {
                        div()
                            .id("statement-kind")
                            .text_xs()
                            .text_color(kind_color)
                            .child(p.label())
                    }))
                    .child(
                        Button::new("explain")
                            .ghost()
                            .small()
                            .label("Explain")
                            .tooltip("Explain the statement (⌘E)")
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(ExplainStatement), cx)
                            }),
                    )
                    .child(
                        Button::new("save")
                            .ghost()
                            .small()
                            .label("Save")
                            .tooltip("Save as a query (⌘S)")
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(SaveQuery), cx)
                            }),
                    )
                    .child(
                        Button::new("run")
                            .primary()
                            .small()
                            .label("Run")
                            .tooltip("Run the selection or the statement (⌘↵)")
                            .on_click(move |_, window, cx| {
                                if has_connection {
                                    window.dispatch_action(Box::new(RunStatement), cx);
                                }
                            }),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(ui::Editor::new(&self.editor).h(gpui::relative(1.))),
            )
    }
}
