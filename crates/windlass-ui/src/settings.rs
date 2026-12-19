//! The settings frame every app starts from: where actions run (the
//! daemon or the embedded registry, with buttons to switch), the files the
//! product reads and writes, then the app's own sections.
//!
//! [`Settings`] is a view: show it in a dialog
//! ([`ui::open_view_dialog`](crate::ui::open_view_dialog)) or as a window's
//! root ([`ui::root`](crate::ui::root)). A switch emits
//! [`SettingsEvent::Reconnect`]; the app calls
//! [`AppConnection::reconnect`] and re-reads what the new backend knows.

use std::path::PathBuf;

use gpui::{
    Context, EventEmitter, FocusHandle, Focusable, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Window, div, px,
};
use windlass_protocol::WireEvent;

use crate::{
    connection::{AppConnection, BackendMode, Target},
    ui::{self, ActiveTheme as _, Button, ButtonVariants as _, Disableable as _, Sizable as _},
};

/// What the frame asks of the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsEvent {
    /// Move every call to `target` (the dialog has closed itself).
    Reconnect(Target),
}

/// A titled group of label/value rows, with an optional note under them.
#[derive(Clone, Debug, Default)]
pub struct SettingsSection {
    pub title: SharedString,
    pub rows: Vec<(SharedString, SharedString)>,
    pub note: Option<SharedString>,
}

impl SettingsSection {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            ..Self::default()
        }
    }

    /// A row.
    #[must_use]
    pub fn row(mut self, label: impl Into<SharedString>, value: impl Into<SharedString>) -> Self {
        self.rows.push((label.into(), value.into()));
        self
    }

    /// A row showing a path, or `none`.
    #[must_use]
    pub fn path(self, label: impl Into<SharedString>, path: Option<PathBuf>) -> Self {
        self.row(label, shown(path))
    }

    /// Text under the rows.
    #[must_use]
    pub fn note(mut self, note: impl Into<SharedString>) -> Self {
        self.note = Some(note.into());
        self
    }
}

fn shown(path: Option<PathBuf>) -> String {
    path.map_or_else(|| "none".to_owned(), |p| p.display().to_string())
}

/// The settings view (see the module docs).
pub struct Settings<E> {
    connection: AppConnection<E>,
    focus: FocusHandle,
    title: SharedString,
    /// The product's own paths, after the policy file and audit log.
    paths: Vec<(SharedString, Option<PathBuf>)>,
    sections: Vec<SettingsSection>,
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
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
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

    /// The frame's sections: where actions run, the files, then the app's.
    pub fn sections(&self) -> Vec<SettingsSection> {
        let options = self.connection.options();
        let identity = &options.identity;
        let mode = self.connection.mode();
        let daemon = SettingsSection::new("Where actions run")
            .row(
                "Actions run",
                format!("{} ({})", mode.label(), self.connection.note()),
            )
            .row(
                "Daemon socket",
                options
                    .socket_path()
                    .map_or_else(|e| e, |p| p.display().to_string()),
            )
            .path(format!("{} binary", options.cli), options.find_cli())
            .note(format!(
                "The daemon is shared with `{cli}` and `{cli} mcp`: an agent's call that needs \
                 approval asks in this window. Embedded, only this window's calls run here.",
                cli = options.cli
            ));
        let mut files = SettingsSection::new("Files")
            .path("Policy file", identity.policy_path())
            .path("Audit log", identity.audit_log_path());
        for (label, path) in &self.paths {
            files = files.path(label.clone(), path.clone());
        }
        let mut out = vec![daemon, files];
        out.extend(self.sections.iter().cloned());
        out
    }
}

impl<E: WireEvent> Render for Settings<E> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.connection.mode();
        let sections = self.sections();
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let sections = sections.into_iter().map(move |section| {
            ui::v_flex()
                .gap_1p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(section.title),
                )
                .children(section.rows.into_iter().map(move |(label, value)| {
                    ui::h_flex()
                        .gap_3()
                        .text_sm()
                        .child(div().w(px(150.)).flex_none().text_color(muted).child(label))
                        .child(div().flex_1().min_w_0().child(value))
                }))
                .children(
                    section
                        .note
                        .map(|note| div().text_xs().text_color(muted).child(note)),
                )
        });
        ui::v_flex()
            .p_4()
            .gap_4()
            .child(div().text_lg().child(self.title.clone()))
            .children(sections)
            .child(
                ui::h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("settings-embedded")
                            .small()
                            .label("Run embedded")
                            .disabled(mode == BackendMode::Embedded)
                            .on_click(cx.listener(|_, _, window, cx| {
                                ui::close_dialog(window, cx);
                                cx.emit(SettingsEvent::Reconnect(Target::Embedded {
                                    reason: "chosen in Settings".into(),
                                }));
                            })),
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
                            .on_click(cx.listener(|_, _, window, cx| {
                                ui::close_dialog(window, cx);
                                cx.emit(SettingsEvent::Reconnect(Target::Daemon { start: true }));
                            })),
                    ),
            )
    }
}
