//! Quarry's widgets: the Windlass shell's [`windlass_ui::ui`] (re-exported
//! whole) plus the few only Quarry needs.
//!
//! With `windlass_ui::ui`, this is the only module of the app that imports
//! `gpui-component`: when its API moves, the fix happens in these two
//! modules.

use gpui::{AppContext as _, Context, Entity, Window};

pub use windlass_ui::ui::*;

/// The SQL editor: tree-sitter highlighting (the `tree-sitter-sql` feature
/// alone), line numbers, soft wrap off.
pub fn sql_editor<V: 'static>(
    value: impl Into<gpui::SharedString>,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<EditorState> {
    let value = value.into();
    cx.new(|cx| {
        EditorState::new(window, cx)
            .language("sql")
            .line_number(true)
            .default_value(value)
    })
}

/// The editor's text, cursor (byte offset) and selected range.
pub fn editor_text(
    editor: &Entity<EditorState>,
    cx: &gpui::App,
) -> (String, usize, std::ops::Range<usize>) {
    let state = editor.read(cx);
    (
        state.value().to_string(),
        state.cursor(),
        state.selected_range(),
    )
}

/// Replaces the editor's text.
pub fn set_editor_text(
    editor: &Entity<EditorState>,
    text: impl Into<gpui::SharedString>,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    let text = text.into();
    editor.update(cx, |state, cx| state.set_value(text, window, cx));
}
