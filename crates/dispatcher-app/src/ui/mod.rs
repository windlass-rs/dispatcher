//! Dispatcher's widgets: the Windlass shell's [`windlass_ui::ui`] (re-exported
//! whole) plus the few only Dispatcher needs.
//!
//! With `windlass_ui::ui`, this is the only module of the app that imports
//! `gpui-component`. gpui-component ships breaking releases weekly, so views
//! import widgets from here; when its API moves, the fix happens in these two
//! modules.

use gpui::{
    App, AppContext as _, Context, Entity, Hsla, ParentElement as _, Styled as _, Window, px,
};
use windlass_ui::chip::Tone;

use crate::present::{self, BadgeTone, StatusClass, TemplateVar, VarStatus};

pub use windlass_ui::ui::*;

/// A short line of prose under or beside a control (a hint, a status
/// sentence): 12 px sans in [`TEXT_3`](windlass_ui::theme::TEXT_3).
/// Captions in mono are for identifiers and numbers, not sentences.
pub fn hint(text: impl Into<gpui::SharedString>) -> gpui::Div {
    use windlass_ui::theme;
    gpui::div()
        .text_size(px(12.))
        .text_color(theme::TEXT_3)
        .child(text.into())
}

/// A request's method as a mono chip: neutral for reads, brighter for
/// writes, soft red for deletes (no rainbow: the theme has one accent).
pub fn method_chip(method: &str) -> gpui::Div {
    use windlass_ui::theme;
    let color = match present::badge_tone(method) {
        BadgeTone::Red => theme::DANGER_SOFT_TEXT,
        BadgeTone::Yellow | BadgeTone::Blue | BadgeTone::Magenta => theme::TEXT,
        BadgeTone::Green | BadgeTone::Cyan | BadgeTone::Muted => theme::TEXT_3,
    };
    gpui::div()
        .flex_none()
        .w(px(38.))
        .font_family(theme::MONO_FONT_FAMILY)
        .text_size(px(10.5))
        .font_weight(theme::WEIGHT_MEDIUM)
        .text_color(color)
        .whitespace_nowrap()
        .child(present::badge_label(method).to_string())
}

/// Colors the `{{variables}}` of a single-line input (the URL): defined
/// ones tinted, missing or unsupported ones in the warning color with a
/// wavy underline. Replaces the input's previous highlights.
pub fn highlight_template(input: &Entity<InputState>, vars: &[TemplateVar], cx: &mut App) {
    use windlass_ui::theme;
    let tinted = |color: Hsla| gpui::HighlightStyle {
        color: Some(color),
        background_color: Some(color.opacity(0.14)),
        ..Default::default()
    };
    let (defined, dynamic) = (
        tinted(theme::SYNTAX_STRING.hsla()),
        tinted(theme::TEXT_2.hsla()),
    );
    let warning = gpui::HighlightStyle {
        color: Some(theme::ACCENT.hsla()),
        underline: Some(gpui::UnderlineStyle {
            thickness: px(1.),
            color: Some(theme::ACCENT.hsla()),
            wavy: true,
        }),
        ..Default::default()
    };
    let decorations = vars
        .iter()
        .map(|var| {
            let style = match var.status {
                VarStatus::Defined => defined,
                VarStatus::Dynamic => dynamic,
                VarStatus::Missing | VarStatus::Unsupported => warning,
            };
            gpui_component::input::TextDecoration::new(var.range.clone(), style)
        })
        .collect();
    input.update(cx, |state, cx| state.set_decorations(decorations, cx));
}

/// The ranges [`highlight_template`] colored, for tests.
#[cfg(test)]
pub fn highlighted_ranges(input: &Entity<InputState>, cx: &App) -> Vec<std::ops::Range<usize>> {
    input
        .read(cx)
        .decorations()
        .iter()
        .map(|d| d.range.clone())
        .collect()
}

/// The chip tone for a response status code: 2xx success, 4xx and 5xx
/// danger, 3xx neutral.
pub fn status_tone(class: StatusClass) -> Tone {
    match class {
        StatusClass::Success => Tone::Success,
        StatusClass::Redirect => Tone::Neutral,
        StatusClass::ClientError | StatusClass::ServerError => Tone::Danger,
    }
}

/// A read-only body viewer (the response): JSON highlighted or plain text
/// with soft wrap. Its built-in search panel is off, so ⌘F reaches the
/// viewer's own search bar, which drives the editor's search engine
/// (`set_search_query`, `next_search_match`, ...).
pub fn body_viewer<V: 'static>(
    json: bool,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<EditorState> {
    cx.new(|cx| {
        let state = EditorState::new(window, cx)
            .line_number(true)
            .searchable(false);
        if json {
            state.language("json").folding(true)
        } else {
            state.soft_wrap(true)
        }
    })
}
