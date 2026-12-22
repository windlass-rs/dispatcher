//! The only module of `windlass-ui` that imports `gpui-component` (and its
//! asset crate).
//!
//! gpui-component ships breaking releases weekly, so views import widgets from
//! here. When its API moves, the fix happens in this module. Types the views
//! must name (widget states, events) are re-exported rather than wrapped.
//!
//! An app re-exports this module from its own `ui` module and adds there the
//! widgets only it needs; that module is then the app's only other place
//! that imports `gpui-component`.

pub mod grid;
mod split;
mod theme;

pub use split::inspector_split;

use std::{cell::Cell, rc::Rc};

use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Entity, FocusHandle, IntoElement as _,
    ParentElement as _, Pixels, SharedString, Styled as _, Window, WindowOptions, point, px,
};

pub use gpui_component::{
    ActiveTheme, Disableable, Icon, IconName, IndexPath, Root, Selectable, Sizable, StyledExt,
    h_flex,
    resizable::{h_resizable, resizable_panel, v_resizable},
    v_flex,
};

pub use gpui_component::{
    WindowExt,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    command::{Command, CommandGroup, CommandItem, CommandState},
    input::{
        Editor, EditorState, Escape, Input, InputEvent, InputState, Search, Textarea, TextareaState,
    },
    list::ListItem,
    notification::Notification,
    select::{Select, SelectEvent, SelectState},
    switch::Switch,
    tab::{Tab, TabBar},
    tree::{TreeEvent, TreeItem, TreeState, tree},
};

/// The asset source that provides gpui-component's icons.
pub fn assets() -> gpui_kit_assets::Assets {
    gpui_kit_assets::Assets
}

/// Initializes the widget library and applies the Windlass theme: the
/// tokens of [`crate::theme`], Geist and Geist Mono (bundled), the rem
/// ([`crate::theme::REM`]) and the control radius.
pub fn init(cx: &mut App) {
    gpui_component::init(cx);
    theme::apply(cx);
}

/// Wraps a window's root view in gpui-component's `Root`, which hosts
/// notifications, dialogs and popovers.
///
/// The window's text defaults to the 13 px body
/// ([`crate::theme::TEXT_BODY`]), the size the widgets draw at, while the
/// rem stays 15 px (so the widget library's spacing and heights keep their
/// steps): text a view doesn't size is body text, not 15 px.
pub fn root(view: impl Into<AnyView>, window: &mut Window, cx: &mut App) -> Entity<Root> {
    cx.new(|cx| Root::new(view, window, cx).text_size(crate::theme::TEXT_BODY))
}

/// How a notification is styled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    Info,
    Success,
    Warning,
    Error,
}

/// Shows a transient notification in `window`.
pub fn notify(
    window: &mut Window,
    kind: NoticeKind,
    message: impl Into<SharedString>,
    cx: &mut App,
) {
    let message = message.into();
    let note = match kind {
        NoticeKind::Info => Notification::info(message),
        NoticeKind::Success => Notification::success(message),
        NoticeKind::Warning => Notification::warning(message),
        NoticeKind::Error => Notification::error(message),
    };
    with_root(window, cx, move |window, cx| {
        window.push_notification(note, cx)
    });
}

/// Opens `view` in a borderless dialog (the command palette, say) and focuses
/// `focus` once it is mounted. Escape closes it.
pub fn open_view_dialog(view: AnyView, focus: FocusHandle, window: &mut Window, cx: &mut App) {
    open_view_dialog_sized(view, focus, px(560.), window, cx);
}

/// [`open_view_dialog`] at `width` (the settings frame is wider than the
/// palette).
pub fn open_view_dialog_sized(
    view: AnyView,
    focus: FocusHandle,
    width: Pixels,
    window: &mut Window,
    cx: &mut App,
) {
    let focus_on_mount = Rc::new(Cell::new(true));
    open_dialog(window, cx, move |dialog, _, _| {
        let view = view.clone();
        let focus = focus.clone();
        let focus_on_mount = focus_on_mount.clone();
        dialog
            .close_button(false)
            .p_0()
            .w(width)
            .rounded(crate::theme::RADIUS_LG)
            .border_color(crate::theme::HAIRLINE)
            .bg(crate::theme::SURFACE)
            .content(move |content, window, cx| {
                if focus_on_mount.replace(false) {
                    let focus = focus.clone();
                    window.defer(cx, move |window, cx| focus.focus(window, cx));
                }
                content.child(view.clone())
            })
    });
}

/// Closes the top dialog (nothing in a window without a [`Root`]).
pub fn close_dialog(window: &mut Window, cx: &mut App) {
    if has_root(window) {
        window.close_dialog(cx);
    }
}

/// Whether `window`'s root view is gpui-component's [`Root`] (see
/// [`root`]), which dialogs and notifications need.
pub fn has_root(window: &Window) -> bool {
    matches!(window.root::<Root>(), Some(Some(_)))
}

/// Runs `f` once `window` has its [`Root`]: now, or, while the window is
/// still being built (inside `open_window`'s closure), right after. A
/// window whose root is another view gets nothing: gpui-component would
/// panic there.
fn with_root(window: &mut Window, cx: &mut App, f: impl FnOnce(&mut Window, &mut App) + 'static) {
    match window.root::<Root>() {
        Some(Some(_)) => f(window, cx),
        // The root view isn't set yet: try again once it is.
        None => window.defer(cx, move |window, cx| {
            if has_root(window) {
                f(window, cx);
            }
        }),
        Some(None) => {}
    }
}

/// `WindowExt::open_dialog` through [`with_root`].
fn open_dialog(
    window: &mut Window,
    cx: &mut App,
    build: impl Fn(
        gpui_component::dialog::Dialog,
        &mut Window,
        &mut App,
    ) -> gpui_component::dialog::Dialog
    + 'static,
) {
    with_root(window, cx, move |window, cx| {
        window.open_dialog(cx, build);
    });
}

/// Called with the JSON dialog's text when the user presses Run.
pub type OnRun = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// Opens a dialog with a JSON editor and Run / Cancel buttons. `on_run`
/// gets the editor's text; the dialog closes after it.
pub fn open_json_dialog(
    title: SharedString,
    hint: SharedString,
    editor: Entity<EditorState>,
    on_run: OnRun,
    window: &mut Window,
    cx: &mut App,
) {
    let focus_on_mount = Rc::new(Cell::new(true));
    open_dialog(window, cx, move |dialog, window, cx| {
        if focus_on_mount.replace(false) {
            let focus = gpui::Focusable::focus_handle(editor.read(cx), cx);
            window.defer(cx, move |window, cx| focus.focus(window, cx));
        }
        let run_editor = editor.clone();
        let on_run = on_run.clone();
        dialog
            .title(title.clone())
            .w(px(560.))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        gpui::div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(hint.clone()),
                    )
                    .child(
                        gpui::div()
                            .h(px(220.))
                            .child(Editor::new(&editor).h(gpui::relative(1.))),
                    ),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("json-cancel")
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(Button::new("json-run").primary().label("Run").on_click(
                        move |_, window, cx| {
                            let text = run_editor.read(cx).value().to_string();
                            window.close_dialog(cx);
                            on_run(text, window, cx);
                        },
                    )),
            )
    });
}

/// A single-line input state with a placeholder and an initial value.
pub fn text_input<V: 'static>(
    placeholder: &'static str,
    value: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<InputState> {
    let value = value.into();
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .default_value(value)
    })
}

/// A masked single-line input (API keys): the value is never drawn.
pub fn masked_input<V: 'static>(
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .masked(true)
    })
}

/// A chat prompt: multi-line, growing to `max_rows`. Enter submits
/// (`InputEvent::PressEnter`), Shift-Enter inserts a newline.
pub fn prompt_input<V: 'static>(
    placeholder: &'static str,
    max_rows: usize,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<TextareaState> {
    cx.new(|cx| {
        TextareaState::new(window, cx)
            .placeholder(placeholder)
            .auto_grow(1, max_rows)
            .submit_on_enter(true)
    })
}

/// Markdown, wrapped and selectable with the mouse. `id` keys the parsed
/// document, so keep it stable for a given row.
pub fn markdown(id: impl Into<gpui::ElementId>, text: impl Into<SharedString>) -> gpui::AnyElement {
    gpui::IntoElement::into_any_element(
        gpui_component::text::TextView::markdown(id, text).selectable(true),
    )
}

/// A plain text tooltip, for `.tooltip(..)` on any element.
pub fn text_tooltip(text: SharedString, window: &mut Window, cx: &mut App) -> AnyView {
    gpui_component::tooltip::Tooltip::new(text).build(window, cx)
}

/// `text` on one line, cut with an ellipsis where it doesn't fit; while it
/// is cut, hovering it shows the whole text in a tooltip. For labels in
/// rows and lists (table cells, nav items, tree rows) that may be too long
/// for their column. `id` must be unique among its siblings.
///
/// The cut is measured as the label is laid out, in the font it inherits,
/// so a label that fits shows no tooltip.
pub fn truncated(
    id: impl Into<gpui::ElementId>,
    text: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    use gpui::{InteractiveElement as _, StatefulInteractiveElement as _};

    let text: SharedString = text.into();
    let cut = Rc::new(Cell::new(false));
    let measured = cut.clone();
    let measure = text.replace(['\n', '\r'], " ");
    let shown = text.clone();
    gpui::div()
        .id(id)
        .relative()
        .min_w_0()
        .truncate()
        .child(text.clone())
        // Laid out with the label's own text style: an empty box over it
        // whose prepaint compares the text's width with the label's.
        .child(
            gpui::canvas(
                move |bounds, window, _| {
                    let style = window.text_style();
                    let size = style.font_size.to_pixels(window.rem_size());
                    let line = window.text_system().shape_line(
                        measure.clone().into(),
                        size,
                        &[style.to_run(measure.len())],
                        None,
                    );
                    measured.set(line.width() > bounds.size.width + px(0.5));
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .tooltip(move |window, cx| {
            if cut.get() {
                text_tooltip(shown.clone(), window, cx)
            } else {
                cx.new(|_| NoTooltip).into()
            }
        })
}

/// What [`truncated`] shows for a label that fits: nothing.
struct NoTooltip;

impl gpui::Render for NoTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
        gpui::Empty
    }
}

/// Called with the secret dialog's value when the user presses Save.
pub type OnSave = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// A dialog with one masked input and Save / Cancel; Enter saves too. The
/// value goes to `on_save` and is never shown; the input is cleared on
/// close.
pub fn open_secret_dialog(
    title: SharedString,
    hint: SharedString,
    input: Entity<InputState>,
    on_save: OnSave,
    window: &mut Window,
    cx: &mut App,
) {
    let focus_on_mount = Rc::new(Cell::new(true));
    open_dialog(window, cx, move |dialog, window, cx| {
        if focus_on_mount.replace(false) {
            let focus = gpui::Focusable::focus_handle(input.read(cx), cx);
            window.defer(cx, move |window, cx| focus.focus(window, cx));
        }
        let save_input = input.clone();
        let enter_input = input.clone();
        let cancel_input = input.clone();
        let close_input = input.clone();
        let on_enter = on_save.clone();
        let on_save = on_save.clone();
        dialog
            .title(title.clone())
            .w(px(480.))
            // Enter in the field confirms the dialog: save, as the button does.
            .on_ok(move |_, window, cx| {
                let value = enter_input.read(cx).value().to_string();
                enter_input.update(cx, |s, cx| s.set_value("", window, cx));
                on_enter(value, window, cx);
                true
            })
            // Esc and a backdrop click close it too: never keep the key.
            .on_close(move |_, window, cx| {
                close_input.update(cx, |s, cx| s.set_value("", window, cx));
            })
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        gpui::div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(hint.clone()),
                    )
                    .child(Input::new(&input)),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("secret-cancel").label("Cancel").on_click(
                        move |_, window, cx| {
                            cancel_input.update(cx, |s, cx| s.set_value("", window, cx));
                            window.close_dialog(cx);
                        },
                    ))
                    .child(Button::new("secret-save").primary().label("Save").on_click(
                        move |_, window, cx| {
                            let value = save_input.read(cx).value().to_string();
                            save_input.update(cx, |s, cx| s.set_value("", window, cx));
                            window.close_dialog(cx);
                            on_save(value, window, cx);
                        },
                    )),
            )
    });
}

/// A dialog with one text input and Cancel / `confirm`; Enter confirms
/// too. `on_ok` gets the trimmed value (never an empty one).
pub fn open_text_dialog(
    title: SharedString,
    hint: SharedString,
    confirm: SharedString,
    input: Entity<InputState>,
    on_ok: OnSave,
    window: &mut Window,
    cx: &mut App,
) {
    let focus_on_mount = Rc::new(Cell::new(true));
    open_dialog(window, cx, move |dialog, window, cx| {
        if focus_on_mount.replace(false) {
            let focus = gpui::Focusable::focus_handle(input.read(cx), cx);
            window.defer(cx, move |window, cx| focus.focus(window, cx));
        }
        let (ok_input, enter_input) = (input.clone(), input.clone());
        let (on_enter, on_ok) = (on_ok.clone(), on_ok.clone());
        dialog
            .title(title.clone())
            .w(px(480.))
            .on_ok(move |_, window, cx| {
                let value = enter_input.read(cx).value().trim().to_owned();
                if value.is_empty() {
                    return false;
                }
                on_enter(value, window, cx);
                true
            })
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        gpui::div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(hint.clone()),
                    )
                    .child(Input::new(&input)),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("text-cancel")
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("text-ok")
                            .primary()
                            .label(confirm.clone())
                            .on_click(move |_, window, cx| {
                                let value = ok_input.read(cx).value().trim().to_owned();
                                if value.is_empty() {
                                    return;
                                }
                                window.close_dialog(cx);
                                on_ok(value, window, cx);
                            }),
                    ),
            )
    });
}

/// Called when the user confirms a destructive dialog.
pub type OnConfirm = Rc<dyn Fn(&mut Window, &mut App)>;

/// A dialog asking to confirm a destructive step: Cancel / `confirm` (red).
/// Esc or a backdrop click cancels.
pub fn open_confirm_dialog(
    title: SharedString,
    message: SharedString,
    confirm: SharedString,
    on_confirm: OnConfirm,
    window: &mut Window,
    cx: &mut App,
) {
    open_dialog(window, cx, move |dialog, _, cx| {
        let on_confirm = on_confirm.clone();
        dialog
            .title(title.clone())
            .w(px(420.))
            .child(
                gpui::div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(message.clone()),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("confirm-cancel")
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("confirm-ok")
                            .danger()
                            .label(confirm.clone())
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                on_confirm(window, cx);
                            }),
                    ),
            )
    });
}

/// A dialog asking to confirm a change, showing its unified diff (a dry
/// run's, say) under `message`: Cancel / `confirm`. Esc or a backdrop
/// click cancels.
pub fn open_diff_confirm_dialog(
    title: SharedString,
    message: SharedString,
    diff: SharedString,
    confirm: SharedString,
    on_confirm: OnConfirm,
    window: &mut Window,
    cx: &mut App,
) {
    open_dialog(window, cx, move |dialog, _, cx| {
        let on_confirm = on_confirm.clone();
        dialog
            .title(title.clone())
            .w(px(720.))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        gpui::div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(message.clone()),
                    )
                    .child(crate::diff::diff_view("confirm-diff", &diff, px(360.), cx)),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("diff-cancel")
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("diff-ok")
                            .primary()
                            .label(confirm.clone())
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                on_confirm(window, cx);
                            }),
                    ),
            )
    });
}

/// A multi-line JSON code editor state.
pub fn json_editor<V: 'static>(
    value: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<EditorState> {
    let value = value.into();
    cx.new(|cx| {
        EditorState::new(window, cx)
            .language("json")
            .line_number(true)
            .folding(true)
            .default_value(value)
    })
}

/// A multi-line plain-text editor state with soft wrap.
pub fn plain_editor<V: 'static>(window: &mut Window, cx: &mut Context<V>) -> Entity<EditorState> {
    cx.new(|cx| {
        EditorState::new(window, cx)
            .line_number(true)
            .soft_wrap(true)
    })
}

/// A select over owned labels, starting at `selected`.
pub fn string_select<V: 'static>(
    labels: Vec<SharedString>,
    selected: Option<usize>,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<SelectState<Vec<SharedString>>> {
    cx.new(|cx| {
        SelectState::new(
            labels,
            selected.map(|row| gpui_component::IndexPath::default().row(row)),
            window,
            cx,
        )
    })
}

/// A select over a fixed list of labels, starting at `selected`.
pub fn label_select<V: 'static>(
    labels: Vec<&'static str>,
    selected: usize,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<SelectState<Vec<&'static str>>> {
    cx.new(|cx| {
        SelectState::new(
            labels,
            Some(gpui_component::IndexPath::default().row(selected)),
            window,
            cx,
        )
    })
}

/// Window options for an integrated title bar: no system title strip, the
/// traffic lights inside the app's top bar (centered in
/// [`TOP_BAR_H`](crate::theme::TOP_BAR_H)), and the app moving the window
/// from [`drag_region`]. Set the bounds and sizes on the result.
pub fn integrated_window_options(title: impl Into<SharedString>) -> WindowOptions {
    WindowOptions {
        titlebar: Some(gpui::TitlebarOptions {
            title: Some(title.into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(18.), px(18.))),
        }),
        app_owns_titlebar_drag: true,
        ..Default::default()
    }
}

/// The space macOS keeps for its traffic lights at the start of an
/// integrated title bar.
pub const TRAFFIC_LIGHTS_W: Pixels = px(88.);

/// `content` (a full-width row) in a bar that moves the window when dragged
/// and zooms it on a double click, `height` tall, with room for the traffic
/// lights on macOS. For windows opened with [`integrated_window_options`].
pub fn drag_region(content: AnyElement, height: Pixels, pad_end: Pixels) -> AnyElement {
    gpui_component::TitleBar::new()
        .h(height)
        .pl(TRAFFIC_LIGHTS_W)
        .pr(pad_end)
        .bg(crate::theme::BG)
        .border_color(crate::theme::HAIRLINE)
        .child(content)
        .into_any_element()
}

/// The keys bound to `action` where the window is focused, or in the key
/// `context` when given (a card's `ApprovalCard`), as the platform writes
/// them (`⌘⇧K`; a chord's strokes joined by a space). `None` when nothing
/// binds it.
pub fn binding_label(
    action: &dyn gpui::Action,
    context: Option<&str>,
    window: &Window,
) -> Option<String> {
    let binding = match context.and_then(|c| gpui::KeyContext::parse(c).ok()) {
        Some(context) => window.highest_precedence_binding_for_action_in_context(action, context),
        None => window.highest_precedence_binding_for_action(action),
    }?;
    let strokes: Vec<String> = binding
        .keystrokes()
        .iter()
        .map(|k| {
            gpui_component::kbd::Kbd::format(&gpui::Keystroke {
                modifiers: *k.modifiers(),
                key: k.key().into(),
                key_char: None,
            })
        })
        .collect();
    (!strokes.is_empty()).then(|| strokes.join(" "))
}

#[cfg(test)]
mod tests {
    use gpui::{IntoElement, Render, TestAppContext, div};

    use super::*;

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    fn open_blank_dialog(window: &mut Window, cx: &mut App) {
        let view = cx.new(|_| Blank);
        let focus = cx.focus_handle();
        open_view_dialog(view.into(), focus, window, cx);
    }

    /// Opened while the window is built (before its `Root` is set), the
    /// dialog shows once it is; a window without a `Root` gets none and
    /// no panic.
    #[gpui::test]
    fn dialogs_wait_for_the_root_and_skip_windows_without_one(cx: &mut TestAppContext) {
        cx.update(init);
        let (_root, vcx) = cx.add_window_view(|window, cx| {
            open_blank_dialog(window, cx);
            notify(window, NoticeKind::Info, "built", cx);
            let blank = cx.new(|_| Blank);
            Root::new(blank, window, cx)
        });
        vcx.run_until_parked();
        assert!(vcx.update(|window, cx| window.has_active_dialog(cx)));

        let (_plain, vcx) = cx.add_window_view(|_, _| Blank);
        vcx.update(|window, cx| {
            assert!(!has_root(window));
            open_blank_dialog(window, cx);
            notify(window, NoticeKind::Info, "ignored", cx);
            close_dialog(window, cx);
        });
        vcx.run_until_parked();
    }
}
