//! Settings, minimal and Quarry's own: where actions run (daemon or
//! embedded, and a switch between them) and the files Quarry reads and
//! writes. windlass-ui has no settings frame yet
//! (docs/plans/quarry-friction.md, "From the desktop app").

use gpui::{
    Context, EventEmitter, FocusHandle, Focusable, IntoElement, ParentElement as _, Render,
    Styled as _, Window, div, px,
};
use quarry_daemon::QUARRY;

use crate::{
    api::{Api, BackendMode, Target},
    ui::{self, ActiveTheme as _, Button, ButtonVariants as _, Disableable as _, Sizable as _},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsEvent {
    Reconnect(Target),
}

pub struct Settings {
    api: Api,
    focus: FocusHandle,
}

impl EventEmitter<SettingsEvent> for Settings {}

impl Settings {
    pub fn new(api: Api, cx: &mut Context<Self>) -> Self {
        Self {
            api,
            focus: cx.focus_handle(),
        }
    }
}

impl Focusable for Settings {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

fn shown(path: Option<std::path::PathBuf>) -> String {
    path.map_or_else(|| "none".to_owned(), |p| p.display().to_string())
}

impl Render for Settings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let mode = self.api.mode();
        let rows = [
            (
                "Actions run",
                format!("{} ({})", mode.label(), self.api.note()),
            ),
            (
                "Daemon socket",
                crate::api::socket_path().map_or_else(|e| e, |p| p.display().to_string()),
            ),
            ("quarry binary", shown(crate::api::find_quarry())),
            ("Policy file", shown(QUARRY.policy_path())),
            ("Audit log", shown(QUARRY.audit_log_path())),
            (
                "Approved workspaces",
                shown(quarry_daemon::known_workspaces_path()),
            ),
            (
                "Passwords",
                match std::env::var(crate::secrets::SECRETS_ENV).ok().as_deref() {
                    Some("memory") => "in memory (QUARRY_SECRETS=memory)".to_owned(),
                    Some("env") => "QUARRY_SECRET_* variables only".to_owned(),
                    _ => "OS keychain, then QUARRY_SECRET_* variables".to_owned(),
                },
            ),
        ];
        let muted = theme.muted_foreground;
        ui::v_flex()
            .p_4()
            .gap_3()
            .child(div().text_lg().child("Quarry settings"))
            .child(
                ui::v_flex()
                    .gap_1p5()
                    .children(rows.into_iter().map(|(label, value)| {
                        ui::h_flex()
                            .gap_3()
                            .text_sm()
                            .child(div().w(px(150.)).flex_none().text_color(muted).child(label))
                            .child(div().flex_1().min_w_0().child(value))
                    })),
            )
            .child(div().text_xs().text_color(muted).child(
                "The daemon is shared with `quarry` and `quarry mcp`: an agent's write \
                         asks for approval in this window. Embedded, only this window's \
                         calls run here.",
            ))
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
                                cx.emit(SettingsEvent::Reconnect(Target::Embedded));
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
