//! The settings frame every app draws its settings in: a header with the
//! title and a close button, a nav of sections on the left, the chosen
//! section on the right as rows (a label and a description on the left,
//! the value or control on the right). Paths show a short name with Copy
//! and Reveal in Finder, never a raw absolute path.
//!
//! Two ways in:
//! - [`SettingsFrame`]: a view over [`SettingsSection`]s, for an app's own
//!   settings (Dispatcher's General, Daemon, Browser extension, ... fit it
//!   as sections whose rows hold switches, selects, inputs and buttons
//!   ([`SettingsSection::control`]) or a whole custom view
//!   ([`SettingsSection::body`])).
//! - [`Settings`]: the frame with the kernel's sections first: where actions
//!   run (the daemon or the embedded registry, with buttons to switch) and
//!   the product's files, then the app's. A switch emits
//!   [`SettingsEvent::Reconnect`]; the app calls
//!   [`AppConnection::reconnect`] and re-reads what the new backend knows.
//!
//! Show either in a dialog ([`open_dialog`]) or as a window's root
//! ([`ui::root`](crate::ui::root), with [`SettingsHost::Window`] so the
//! close button closes the window). The building blocks ([`frame`],
//! [`section_header`], [`row`], [`path_row`]) are public for a settings
//! window that draws itself.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui::{
    AnyElement, AnyView, App, ClipboardItem, Context, Div, ElementId, Entity, EventEmitter,
    FocusHandle, Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use windlass_protocol::WireEvent;

use crate::{
    connection::{AppConnection, BackendMode, Target},
    theme::{self, TextScale as _},
    ui::{self, Button, ButtonVariants as _, Disableable as _, IconName, Sizable as _},
};

/// The frame's size in a dialog.
pub const DIALOG_WIDTH: Pixels = px(780.);
/// The frame's height in a dialog.
pub const DIALOG_HEIGHT: Pixels = px(540.);
/// The section nav's width.
const NAV_WIDTH: Pixels = px(196.);

/// What the frame asks of the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsEvent {
    /// Move every call to `target` (the dialog has closed itself).
    Reconnect(Target),
}

/// Where the frame is shown: what its close button closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SettingsHost {
    /// In a dialog: close the top dialog.
    #[default]
    Dialog,
    /// As a window's root: close the window.
    Window,
}

impl SettingsHost {
    fn close(self, window: &mut Window, cx: &mut App) {
        match self {
            SettingsHost::Dialog => ui::close_dialog(window, cx),
            SettingsHost::Window => window.remove_window(),
        }
    }
}

/// Called with a nav entry's index.
type OnSelect = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// Builds a row's control when the frame renders.
pub type ControlBuilder = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

/// One row of a section.
#[derive(Clone)]
pub enum SettingsItem {
    /// A value, as text on the right.
    Text {
        label: SharedString,
        description: Option<SharedString>,
        value: SharedString,
    },
    /// A file or folder: its short name, Copy and Reveal in Finder.
    Path {
        label: SharedString,
        description: Option<SharedString>,
        path: Option<PathBuf>,
    },
    /// A control on the right (a switch, a select, an input, buttons).
    Control {
        label: SharedString,
        description: Option<SharedString>,
        control: ControlBuilder,
    },
}

impl std::fmt::Debug for SettingsItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SettingsItem::Text { label, value, .. } => {
                f.debug_tuple("Text").field(label).field(value).finish()
            }
            SettingsItem::Path { label, path, .. } => {
                f.debug_tuple("Path").field(label).field(path).finish()
            }
            SettingsItem::Control { label, .. } => f.debug_tuple("Control").field(label).finish(),
        }
    }
}

impl SettingsItem {
    /// The row's label.
    pub fn label(&self) -> &SharedString {
        match self {
            SettingsItem::Text { label, .. }
            | SettingsItem::Path { label, .. }
            | SettingsItem::Control { label, .. } => label,
        }
    }
}

/// A section of the frame: a nav entry, a title, rows, a note under them
/// and optionally a custom view after them.
#[derive(Clone, Debug, Default)]
pub struct SettingsSection {
    pub title: SharedString,
    /// One line under the title.
    pub description: Option<SharedString>,
    pub items: Vec<SettingsItem>,
    pub note: Option<SharedString>,
    /// Drawn after the rows (a list with its own buttons, say).
    pub body: Option<AnyView>,
}

impl SettingsSection {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            ..Self::default()
        }
    }

    /// One line under the title.
    #[must_use]
    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// A row showing a value.
    #[must_use]
    pub fn row(mut self, label: impl Into<SharedString>, value: impl Into<SharedString>) -> Self {
        self.items.push(SettingsItem::Text {
            label: label.into(),
            description: None,
            value: value.into(),
        });
        self
    }

    /// A row showing a value, with a description under its label.
    #[must_use]
    pub fn described_row(
        mut self,
        label: impl Into<SharedString>,
        description: impl Into<SharedString>,
        value: impl Into<SharedString>,
    ) -> Self {
        self.items.push(SettingsItem::Text {
            label: label.into(),
            description: Some(description.into()),
            value: value.into(),
        });
        self
    }

    /// A row showing a path (short name, Copy, Reveal in Finder), or
    /// `none`.
    #[must_use]
    pub fn path(mut self, label: impl Into<SharedString>, path: Option<PathBuf>) -> Self {
        self.items.push(SettingsItem::Path {
            label: label.into(),
            description: None,
            path,
        });
        self
    }

    /// A row with a control on the right, built at each render.
    #[must_use]
    pub fn control<E: IntoElement>(
        mut self,
        label: impl Into<SharedString>,
        description: Option<SharedString>,
        control: impl Fn(&mut Window, &mut App) -> E + 'static,
    ) -> Self {
        self.items.push(SettingsItem::Control {
            label: label.into(),
            description,
            control: Rc::new(move |window, cx| control(window, cx).into_any_element()),
        });
        self
    }

    /// Text under the rows.
    #[must_use]
    pub fn note(mut self, note: impl Into<SharedString>) -> Self {
        self.note = Some(note.into());
        self
    }

    /// A custom view after the rows.
    #[must_use]
    pub fn body(mut self, view: impl Into<AnyView>) -> Self {
        self.body = Some(view.into());
        self
    }
}

/// `path` as the frame shows it: under the home directory, `~/` and the
/// rest; a long path keeps its first and last two components around a `…`
/// (`~/Library/…/capstan/policy.toml`).
pub fn short_path(path: &Path, home: Option<&Path>) -> String {
    let (prefix, rest) = match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) => ("~/".to_owned(), rest.to_path_buf()),
        None => (
            if path.has_root() { "/" } else { "" }.to_owned(),
            path.components()
                .filter(|c| !matches!(c, std::path::Component::RootDir))
                .collect(),
        ),
    };
    let parts: Vec<String> = rest
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let body = if parts.len() > 4 {
        format!(
            "{}/…/{}/{}",
            parts[0],
            parts[parts.len() - 2],
            parts[parts.len() - 1]
        )
    } else {
        parts.join("/")
    };
    if body.is_empty() && prefix == "~/" {
        "~".to_owned()
    } else {
        format!("{prefix}{body}")
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// The frame: a header (title, close button) over the section nav and
/// `body`. `on_close` runs on the close button.
pub fn frame(
    title: impl Into<SharedString>,
    nav: impl IntoElement,
    body: impl IntoElement,
    on_close: impl Fn(&mut Window, &mut App) + 'static,
) -> Div {
    ui::v_flex()
        .size_full()
        .bg(theme::SURFACE)
        .text_body()
        .text_color(theme::TEXT)
        .child(
            ui::h_flex()
                .flex_none()
                .h(theme::HEADER_ROW_H + theme::SPACE_12)
                .px(theme::SPACE_16)
                .border_b_1()
                .border_color(theme::HAIRLINE)
                .child(div().flex_1().text_emphasis().child(title.into()))
                .child(
                    Button::new("settings-close")
                        .ghost()
                        .small()
                        .icon(IconName::Close)
                        .tooltip("Close")
                        .on_click(move |_, window, cx| on_close(window, cx)),
                ),
        )
        .child(
            ui::h_flex()
                .flex_1()
                .min_h_0()
                .items_start()
                .child(
                    ui::v_flex()
                        .flex_none()
                        .w(NAV_WIDTH)
                        .h_full()
                        .p(theme::SPACE_10)
                        .gap(px(1.))
                        .border_r_1()
                        .border_color(theme::HAIRLINE)
                        .bg(theme::BG)
                        .child(nav),
                )
                .child(
                    div()
                        .id("settings-body")
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .overflow_y_scroll()
                        .px(theme::SPACE_24)
                        .py(theme::SPACE_20)
                        .child(body),
                ),
        )
}

/// One nav entry: `label`, on [`theme::RAISED`] when `active`.
pub fn nav_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    ui::h_flex()
        .id(id)
        .h(px(30.))
        .px(theme::SPACE_8)
        .rounded(theme::RADIUS_SM)
        .cursor_pointer()
        .map(|el| {
            if active {
                el.bg(theme::RAISED).text_color(theme::TEXT)
            } else {
                el.text_color(theme::TEXT_2)
                    .hover(|s| s.bg(theme::HOVER).text_color(theme::TEXT))
            }
        })
        .child(div().truncate().child(label.into()))
        .on_click(move |_, window, cx| on_click(window, cx))
}

/// A section's title and its one-line description.
pub fn section_header(
    title: impl Into<SharedString>,
    description: Option<SharedString>,
) -> impl IntoElement {
    ui::v_flex()
        .gap(theme::SPACE_4)
        .pb(theme::SPACE_12)
        .child(div().text_title().child(title.into()))
        .children(description.map(|d| div().text_color(theme::TEXT_2).child(d)))
}

/// A row: `label` (and `description` under it) on the left, `control` on
/// the right, a soft hairline above.
pub fn row(
    label: impl Into<SharedString>,
    description: Option<SharedString>,
    control: impl IntoElement,
) -> Div {
    ui::h_flex()
        .w_full()
        .min_h(px(52.))
        .py(theme::SPACE_10)
        .gap(theme::SPACE_16)
        .border_t_1()
        .border_color(theme::HAIRLINE_SOFT)
        .child(
            ui::v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(div().child(label.into()))
                .children(
                    description.map(|d| div().text_caption().text_color(theme::TEXT_3).child(d)),
                ),
        )
        .child(
            ui::h_flex()
                .flex_none()
                .max_w(px(320.))
                .gap(theme::SPACE_8)
                .justify_end()
                .child(control),
        )
}

/// A value on the right of a [`row`]: mono, secondary, truncated.
pub fn value_text(value: impl Into<SharedString>) -> impl IntoElement {
    let value: SharedString = value.into();
    div()
        .min_w_0()
        .text_mono()
        .text_color(theme::TEXT_2)
        .truncate()
        .child(value)
}

/// A path row: the short name (the full path as a tooltip), Copy and
/// Reveal in Finder; `none` when there is no path. `id` must be unique in
/// the window.
pub fn path_row(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    description: Option<SharedString>,
    path: Option<PathBuf>,
) -> Div {
    let id: SharedString = id.into();
    let Some(path) = path else {
        return row(label, description, value_text("none"));
    };
    let full: SharedString = path.display().to_string().into();
    let shown = short_path(&path, home_dir().as_deref());
    let copy_text = full.clone();
    let control = ui::h_flex()
        .gap(theme::SPACE_4)
        .min_w_0()
        .child(
            div()
                .id(SharedString::from(format!("{id}-path")))
                .min_w_0()
                .mr(theme::SPACE_4)
                .text_mono()
                .text_color(theme::TEXT_2)
                .truncate()
                .child(shown)
                .tooltip(move |window, cx| ui::text_tooltip(full.clone(), window, cx)),
        )
        .child(
            Button::new(SharedString::from(format!("{id}-copy")))
                .ghost()
                .xsmall()
                .label("Copy")
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_text.to_string()));
                }),
        )
        .child(
            Button::new(SharedString::from(format!("{id}-reveal")))
                .ghost()
                .xsmall()
                .label(reveal_label())
                .on_click(move |_, _, cx| cx.reveal_path(&path)),
        );
    row(label, description, control)
}

/// "Reveal in Finder" on macOS, "Show in folder" elsewhere.
fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Reveal in Finder"
    } else {
        "Show in folder"
    }
}

/// `section` as the frame's body: header, rows, note, custom view.
pub fn section_body(section: &SettingsSection, window: &mut Window, cx: &mut App) -> Div {
    let key = section.title.to_lowercase().replace(' ', "-");
    let rows = section
        .items
        .iter()
        .enumerate()
        .map(|(ix, item)| match item {
            SettingsItem::Text {
                label,
                description,
                value,
            } => row(
                label.clone(),
                description.clone(),
                value_text(value.clone()),
            ),
            SettingsItem::Path {
                label,
                description,
                path,
            } => path_row(
                format!("{key}-{ix}"),
                label.clone(),
                description.clone(),
                path.clone(),
            ),
            SettingsItem::Control {
                label,
                description,
                control,
            } => row(label.clone(), description.clone(), control(window, cx)),
        })
        .collect::<Vec<_>>();
    ui::v_flex()
        .w_full()
        .child(section_header(
            section.title.clone(),
            section.description.clone(),
        ))
        .children(rows)
        .when_some(section.note.clone(), |el, note| {
            el.child(
                div()
                    .pt(theme::SPACE_12)
                    .border_t_1()
                    .border_color(theme::HAIRLINE_SOFT)
                    .text_caption()
                    .text_color(theme::TEXT_3)
                    .child(note),
            )
        })
        .when_some(section.body.clone(), |el, body| {
            el.child(div().pt(theme::SPACE_12).child(body))
        })
}

/// The nav for `sections`, `active` highlighted; a click calls `select`
/// with the section's index.
fn nav_for(
    sections: &[SettingsSection],
    active: usize,
    select: OnSelect,
) -> Vec<AnyElement> {
    sections
        .iter()
        .enumerate()
        .map(|(ix, s)| {
            let select = select.clone();
            nav_item(
                SharedString::from(format!("settings-nav-{ix}")),
                s.title.clone(),
                ix == active,
                move |window, cx| select(ix, window, cx),
            )
            .into_any_element()
        })
        .collect()
}

/// Opens a settings view in a dialog sized for the frame, focusing it.
pub fn open_dialog<V: Render + Focusable>(view: Entity<V>, window: &mut Window, cx: &mut App) {
    let focus = view.read(cx).focus_handle(cx);
    ui::open_view_dialog_sized(view.into(), focus, DIALOG_WIDTH, window, cx);
}

/// A settings view over the app's own sections (see the module docs).
pub struct SettingsFrame {
    title: SharedString,
    sections: Vec<SettingsSection>,
    active: usize,
    host: SettingsHost,
    focus: FocusHandle,
}

impl std::fmt::Debug for SettingsFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsFrame")
            .field("title", &self.title)
            .field("sections", &self.sections.len())
            .field("active", &self.active)
            .finish_non_exhaustive()
    }
}

impl Focusable for SettingsFrame {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SettingsFrame {
    pub fn new(title: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            title: title.into(),
            sections: Vec::new(),
            active: 0,
            host: SettingsHost::Dialog,
            focus: cx.focus_handle(),
        }
    }

    /// Adds a section.
    #[must_use]
    pub fn section(mut self, section: SettingsSection) -> Self {
        self.sections.push(section);
        self
    }

    /// Where the frame is shown ([`SettingsHost::Dialog`] by default).
    #[must_use]
    pub fn host(mut self, host: SettingsHost) -> Self {
        self.host = host;
        self
    }

    /// Replaces the sections (keeps the chosen one when it still exists).
    pub fn set_sections(&mut self, sections: Vec<SettingsSection>, cx: &mut Context<Self>) {
        self.sections = sections;
        self.active = self.active.min(self.sections.len().saturating_sub(1));
        cx.notify();
    }

    /// Shows the section at `ix`.
    pub fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.sections.len() {
            self.active = ix;
            cx.notify();
        }
    }

    /// The section shown.
    pub fn active(&self) -> usize {
        self.active
    }
}

impl Render for SettingsFrame {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.weak_entity();
        let select: OnSelect = Rc::new(move |ix, _, cx| {
            owner.update(cx, |this, cx| this.select(ix, cx)).ok();
        });
        let nav = nav_for(&self.sections, self.active, select);
        let body = self
            .sections
            .get(self.active)
            .map(|s| section_body(s, window, cx));
        let host = self.host;
        div()
            .track_focus(&self.focus)
            .w_full()
            .h(DIALOG_HEIGHT)
            .child(frame(
                self.title.clone(),
                div().children(nav),
                div().children(body),
                move |window, cx| host.close(window, cx),
            ))
    }
}

/// The settings view with the kernel's sections (see the module docs).
pub struct Settings<E> {
    connection: AppConnection<E>,
    focus: FocusHandle,
    title: SharedString,
    /// The product's own paths, after the policy file and audit log.
    paths: Vec<(SharedString, Option<PathBuf>)>,
    sections: Vec<SettingsSection>,
    active: usize,
    host: SettingsHost,
}

impl<E> std::fmt::Debug for Settings<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings")
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

impl<E: 'static> EventEmitter<SettingsEvent> for Settings<E> {}

impl<E: 'static> Focusable for Settings<E> {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<E: WireEvent> Settings<E> {
    /// The frame for `connection`, titled `<display name> settings`.
    pub fn new(connection: AppConnection<E>, cx: &mut Context<Self>) -> Self {
        let title = format!("{} settings", connection.options().identity.display_name).into();
        Self {
            connection,
            focus: cx.focus_handle(),
            title,
            paths: Vec::new(),
            sections: Vec::new(),
            active: 0,
            host: SettingsHost::Dialog,
        }
    }

    /// Adds a path to the "Files" section.
    #[must_use]
    pub fn path(mut self, label: impl Into<SharedString>, path: Option<PathBuf>) -> Self {
        self.paths.push((label.into(), path));
        self
    }

    /// Adds an app section after the frame's own.
    #[must_use]
    pub fn section(mut self, section: SettingsSection) -> Self {
        self.sections.push(section);
        self
    }

    /// Where the frame is shown ([`SettingsHost::Dialog`] by default).
    #[must_use]
    pub fn host(mut self, host: SettingsHost) -> Self {
        self.host = host;
        self
    }

    /// Shows the section at `ix` (the frame's own count: "Where actions
    /// run" is 0, "Files" 1, the app's from 2).
    pub fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.active = ix;
        cx.notify();
    }

    /// The frame's sections: where actions run, the files, then the app's.
    /// The switch buttons are added at render ([`Render`]).
    pub fn sections(&self) -> Vec<SettingsSection> {
        let options = self.connection.options();
        let identity = &options.identity;
        let mode = self.connection.mode();
        let daemon = SettingsSection::new("Where actions run")
            .description(format!(
                "The daemon is shared with `{cli}` and `{cli} mcp`: an agent's call that needs \
                 approval asks in this window. Embedded, only this window's calls run here.",
                cli = options.cli
            ))
            .described_row("Actions run", self.connection.note(), mode.label())
            .path("Daemon socket", options.socket_path().ok())
            .path(format!("{} binary", options.cli), options.find_cli());
        let mut files = SettingsSection::new("Files")
            .description("What this app reads and writes.")
            .path("Policy file", identity.policy_path())
            .path("Audit log", identity.audit_log_path());
        for (label, path) in &self.paths {
            files = files.path(label.clone(), path.clone());
        }
        let mut out = vec![daemon, files];
        out.extend(self.sections.iter().cloned());
        out
    }

    /// The switch buttons of "Where actions run".
    fn switch_control(&self, cx: &mut Context<Self>) -> SettingsItem {
        let mode = self.connection.mode();
        let owner = cx.weak_entity();
        let host = self.host;
        SettingsItem::Control {
            label: "Switch".into(),
            description: Some("Reconnect to the daemon, or run this window's calls here.".into()),
            control: Rc::new(move |_, _| {
                let (embedded, daemon) = (owner.clone(), owner.clone());
                ui::h_flex()
                    .gap(theme::SPACE_8)
                    .child(
                        Button::new("settings-embedded")
                            .outline()
                            .small()
                            .label("Run embedded")
                            .disabled(mode == BackendMode::Embedded)
                            .on_click(move |_, window, cx| {
                                host.close(window, cx);
                                embedded
                                    .update(cx, |_, cx| {
                                        cx.emit(SettingsEvent::Reconnect(Target::Embedded {
                                            reason: "chosen in Settings".into(),
                                        }));
                                    })
                                    .ok();
                            }),
                    )
                    .child(
                        Button::new("settings-daemon")
                            .small()
                            .primary()
                            .label(if mode == BackendMode::Daemon {
                                "Reconnect to the daemon"
                            } else {
                                "Use the daemon"
                            })
                            .on_click(move |_, window, cx| {
                                host.close(window, cx);
                                daemon
                                    .update(cx, |_, cx| {
                                        cx.emit(SettingsEvent::Reconnect(Target::Daemon {
                                            start: true,
                                        }));
                                    })
                                    .ok();
                            }),
                    )
                    .into_any_element()
            }),
        }
    }
}

impl<E: WireEvent> Render for Settings<E> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut sections = self.sections();
        let switch = self.switch_control(cx);
        if let Some(first) = sections.first_mut() {
            first.items.insert(1, switch);
        }
        self.active = self.active.min(sections.len().saturating_sub(1));
        let owner = cx.weak_entity();
        let select: OnSelect = Rc::new(move |ix, _, cx| {
            owner.update(cx, |this, cx| this.select(ix, cx)).ok();
        });
        let nav = nav_for(&sections, self.active, select);
        let body = sections
            .get(self.active)
            .map(|s| section_body(s, window, cx));
        let host = self.host;
        div()
            .track_focus(&self.focus)
            .w_full()
            .h(DIALOG_HEIGHT)
            .child(frame(
                self.title.clone(),
                div().children(nav),
                div().children(body),
                move |window, cx| host.close(window, cx),
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_shortened() {
        let home = Path::new("/Users/ada");
        assert_eq!(
            short_path(
                Path::new("/Users/ada/Library/Application Support/capstan/policy.toml"),
                Some(home)
            ),
            "~/Library/Application Support/capstan/policy.toml"
        );
        assert_eq!(
            short_path(
                Path::new("/Users/ada/Library/Application Support/x/state/audit.jsonl"),
                Some(home)
            ),
            "~/Library/…/state/audit.jsonl"
        );
        assert_eq!(short_path(Path::new("/Users/ada"), Some(home)), "~");
        assert_eq!(
            short_path(Path::new("/private/tmp/a/b/c/kube.config"), Some(home)),
            "/private/…/c/kube.config"
        );
        assert_eq!(short_path(Path::new("/etc/hosts"), None), "/etc/hosts");
        assert_eq!(short_path(Path::new("rel/file"), None), "rel/file");
    }

    #[test]
    fn sections_build_rows() {
        let s = SettingsSection::new("General")
            .description("Basics")
            .row("Theme", "dark")
            .path("Config", Some(PathBuf::from("/tmp/x.toml")))
            .control("Auto-refresh", None, |_, _| div())
            .note("A note");
        let labels: Vec<&str> = s.items.iter().map(|i| i.label().as_ref()).collect();
        assert_eq!(labels, ["Theme", "Config", "Auto-refresh"]);
        assert_eq!(s.description.as_deref(), Some("Basics"));
    }
}
