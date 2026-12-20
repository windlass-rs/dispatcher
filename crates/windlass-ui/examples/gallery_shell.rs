//! The shell pieces on screen, with fake data: the top bar (a production
//! context pill, the approvals pill), the command palette (open at start),
//! two approval cards docked bottom left (one with a diff) and a settings
//! window (open at start too).
//!
//! ```sh
//! cargo run -p windlass-ui --example gallery_shell
//! ```
//!
//! Keys: ⌘K palette, ⌘, settings, ⌘↵ / ⌘⌫ on a focused card, Escape closes
//! the palette.

use std::{
    cell::Cell,
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};

use futures::{FutureExt as _, future::BoxFuture};
use gpui::{
    App, AppContext as _, Bounds, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, KeyBinding, ParentElement as _, Render, Styled as _, Window, WindowBounds,
    WindowOptions, actions, div, point, px, size,
};
use serde_json::{Value, json};
use windlass_core::action::{ActionError, Caller, PendingApproval};
use windlass_ui::{
    ActionClient,
    approvals::{
        self, APPROVAL_CONTEXT, AllowOnce, ApprovalDetail, ApprovalPresenter, ApprovalStack,
        DenyApproval, DockCorner,
    },
    palette::{Palette, PaletteChosen, PaletteEntry},
    settings::{self, SettingsFrame, SettingsHost, SettingsSection},
    status::{self, BackendMode},
    theme::{self, TextScale as _},
    top_bar::{ContextPill, TopBar},
    ui::{self, Sizable as _},
};

actions!(
    gallery,
    [OpenPalette, OpenSettings, Refresh, GoItems, GoActivity]
);

/// Answers every call: the cards' Allow and Deny resolve at once.
struct FakeClient;

impl ActionClient for FakeClient {
    fn invoke(&self, action: &str, _: Value) -> BoxFuture<'static, Result<Value, ActionError>> {
        let out = match action {
            "approval.list" => json!({ "approvals": [] }),
            _ => json!({}),
        };
        async move { Ok(out) }.boxed()
    }
}

/// Details and a diff for the change card.
struct FakePresenter;

impl ApprovalPresenter for FakePresenter {
    fn details(&self, approval: &PendingApproval) -> Vec<ApprovalDetail> {
        if approval.approval_id == "apply" {
            vec![
                ApprovalDetail::new("Target", "staging-east / payments"),
                ApprovalDetail::new("Tier", "production").emphasized(),
            ]
        } else {
            Vec::new()
        }
    }

    fn diff(&self, approval: &PendingApproval) -> Option<String> {
        (approval.approval_id == "apply").then(|| {
            "--- live/config/feature-flags\n+++ applied/config/feature-flags\n@@ -1,3 +1,3 @@\n data:\n-  checkout_v2: \"off\"\n-  rollout_percent: \"0\"\n+  checkout_v2: \"on\"\n+  rollout_percent: \"25\"\n"
                .to_owned()
        })
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(0))
        .unwrap_or(0)
}

fn approval(
    id: &str,
    caller: Caller,
    action: &str,
    summary: &str,
    input: Value,
) -> PendingApproval {
    let now = now_ms();
    PendingApproval {
        approval_id: id.into(),
        caller,
        action: action.into(),
        summary: summary.into(),
        input,
        created_ms: now,
        expires_ms: now + 596_000,
        grantable: true,
        grant_scope: None,
        context: None,
        invocation_id: None,
    }
}

#[derive(Clone, Copy, Debug)]
enum Cmd {
    Refresh,
    Items,
    Activity,
    Settings,
    Action,
}

fn entries(window: &Window) -> Vec<PaletteEntry<Cmd>> {
    let action = |title: &str, id: &str, effect: &'static str| PaletteEntry {
        title: title.into(),
        detail: id.into(),
        effect,
        group: windlass_ui::palette::ACTIONS_GROUP.into(),
        shortcut: None,
        command: Cmd::Action,
    };
    vec![
        PaletteEntry::ui("Go to Items", Cmd::Items)
            .group("Navigation")
            .bound_to(&GoItems, window),
        PaletteEntry::ui("Go to Activity", Cmd::Activity)
            .group("Navigation")
            .bound_to(&GoActivity, window),
        PaletteEntry::ui("Refresh", Cmd::Refresh).bound_to(&Refresh, window),
        PaletteEntry::ui("Settings…", Cmd::Settings).bound_to(&OpenSettings, window),
        action("List items", "item.list", "read"),
        action("Apply a change", "item.apply", "write"),
        action("Delete an item", "item.delete", "write"),
        action("Call a webhook", "hook.call", "external"),
        action("Show the audit log", "audit.tail", "read"),
    ]
}

struct Gallery {
    focus: FocusHandle,
    approvals: Entity<ApprovalStack>,
}

impl Focusable for Gallery {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Gallery {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let approvals = cx.new(|_| ApprovalStack::new(Rc::new(FakeClient), Rc::new(FakePresenter)));
        approvals.update(cx, |stack, cx| {
            stack.requested(
                approval(
                    "apply",
                    Caller::AgentCli {
                        harness: "claude-code".into(),
                    },
                    "item.apply",
                    "Apply config/feature-flags in payments on prod",
                    json!({ "target": "config/feature-flags", "scope": "payments", "dry_run": false }),
                ),
                window,
                cx,
            );
            stack.requested(
                approval(
                    "call",
                    Caller::Mcp {
                        client: "cursor".into(),
                    },
                    "hook.call",
                    "Call POST hooks.example.com/deploy",
                    json!({ "url": "https://hooks.example.com/deploy", "method": "POST" }),
                ),
                window,
                cx,
            );
            stack.set_expanded(true, cx);
        });
        cx.observe(&approvals, |_, _, cx| cx.notify()).detach();
        Self {
            focus: cx.focus_handle(),
            approvals,
        }
    }

    fn open_palette(&mut self, _: &OpenPalette, window: &mut Window, cx: &mut Context<Self>) {
        let entries = entries(window);
        let palette = cx.new(|cx| Palette::new(entries, window, cx));
        cx.subscribe_in(
            &palette,
            window,
            |_, _, PaletteChosen(entry), window, cx| {
                ui::close_dialog(window, cx);
                if let Cmd::Settings = entry.command {
                    open_settings(cx);
                }
                ui::notify(
                    window,
                    ui::NoticeKind::Info,
                    format!("Chose {} ({:?})", entry.title, entry.command),
                    cx,
                );
            },
        )
        .detach();
        let focus = palette.read(cx).state().read(cx).focus_handle(cx);
        ui::open_view_dialog(palette.into(), focus, window, cx);
    }
}

impl Render for Gallery {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pending = self.approvals.read(cx).count();
        let stack = self.approvals.clone();
        let bar = TopBar::new("Windlass")
            .integrated(true)
            .pill(
                ContextPill::new("ctx", "staging-east")
                    .chip("PROD")
                    .danger(true)
                    .tooltip("https://10.0.0.1:6443"),
            )
            .separator()
            .pill(ContextPill::new("scope", "payments"))
            .on_search(
                cx.listener(|this, _, window, cx| this.open_palette(&OpenPalette, window, cx)),
            )
            .approvals(pending, move |_, window, cx| {
                if let Some(focus) = stack.read(cx).first_focus() {
                    focus.focus(window, cx);
                }
            })
            .on_settings(|_, _, cx| open_settings(cx));
        let body = ui::v_flex()
            .flex_1()
            .min_h_0()
            .px(theme::SPACE_24)
            .py(theme::SPACE_20)
            .gap(theme::SPACE_4)
            .child(div().text_page_title().child("Shell gallery"))
            .child(
                div()
                    .text_mono()
                    .text_color(theme::TEXT_3)
                    .child("top bar · palette · settings · approval cards"),
            )
            .child(
                div()
                    .pt(theme::SPACE_16)
                    .text_color(theme::TEXT_2)
                    .child("⌘K opens the palette, ⌘, the settings window. Focus a card (click it) for ⌘↵ and ⌘⌫."),
            );
        let status_bar = status::bar(cx)
            .child(status::backend_indicator(
                BackendMode::Daemon,
                "the gallery fakes its backend".into(),
                cx,
            ))
            .child("staging-east · payments")
            .child(div().flex_1())
            .child(format!("{pending} pending"));
        ui::v_flex()
            .id("gallery")
            .key_context("Gallery")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::open_palette))
            .on_action(cx.listener(|_, _: &OpenSettings, _, cx| open_settings(cx)))
            .relative()
            .size_full()
            .bg(theme::BG)
            .text_color(theme::TEXT)
            .font_family(theme::FONT_FAMILY)
            .text_body()
            .child(bar)
            .child(body)
            .child(status_bar)
            .child(approvals::dock(
                self.approvals.clone(),
                DockCorner::BottomLeft,
            ))
    }
}

fn open_settings(cx: &mut App) {
    let bounds = Bounds::centered(
        None,
        size(settings::DIALOG_WIDTH, settings::DIALOG_HEIGHT),
        cx,
    );
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: bounds.origin + point(px(160.), px(120.)),
            size: bounds.size,
        })),
        ..Default::default()
    };
    cx.open_window(options, |window, cx| {
        let open_at_login = Rc::new(Cell::new(true));
        let frame = cx.new(|cx| {
            let toggle = open_at_login.clone();
            let name = ui::text_input("Name", "payments", window, cx);
            SettingsFrame::new("Windlass settings", cx)
                .host(SettingsHost::Window)
                .section(
                    SettingsSection::new("General")
                        .description("How the app starts and looks.")
                        .control(
                            "Open at login",
                            Some("Start the app when you log in.".into()),
                            move |_, _| {
                                let toggle = toggle.clone();
                                ui::Switch::new("open-at-login")
                                    .checked(toggle.get())
                                    .on_click(move |checked, window, _| {
                                        toggle.set(*checked);
                                        window.refresh();
                                    })
                            },
                        )
                        .control(
                            "Workspace name",
                            Some("Shown in the window title.".into()),
                            move |_, _| div().w(px(220.)).child(ui::Input::new(&name).small()),
                        )
                        .row("Theme", "Windlass dark"),
                )
                .section(
                    SettingsSection::new("Daemon")
                        .description("Where actions run.")
                        .described_row("Actions run", "found a running daemon", "daemon")
                        .control("Switch", None, |_, _| {
                            ui::h_flex()
                                .gap(theme::SPACE_8)
                                .child(ui::Button::new("embedded").label("Run embedded"))
                                .child(ui::Button::new("daemon").label("Reconnect"))
                        })
                        .note("The daemon is shared with the CLI and its MCP server."),
                )
                .section(
                    SettingsSection::new("Files")
                        .description("What the app reads and writes.")
                        .path(
                            "Policy file",
                            home().map(|h| {
                                h.join("Library/Application Support/windlass/policy.toml")
                            }),
                        )
                        .path(
                            "Audit log",
                            home().map(|h| {
                                h.join("Library/Application Support/windlass/state/audit.jsonl")
                            }),
                        )
                        .path("Not created yet", None),
                )
                .section(
                    SettingsSection::new("Approvals")
                        .description("What agents may do without asking.")
                        .row("Session grants", "2 active")
                        .control("Grants", None, |_, _| {
                            ui::Button::new("revoke").label("Revoke all")
                        }),
                )
                .section(SettingsSection::new("Advanced").row("Version", "0.0.0-gallery"))
        });
        let focus = frame.read(cx).focus_handle(cx);
        focus.focus(window, cx);
        ui::root(frame, window, cx)
    })
    .detach();
}

fn home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").map(Into::into)
}

fn main() {
    gpui_platform::application()
        .with_assets(ui::assets())
        .run(|cx: &mut App| {
            ui::init(cx);
            cx.bind_keys([
                KeyBinding::new("cmd-k", OpenPalette, None),
                KeyBinding::new("cmd-,", OpenSettings, None),
                KeyBinding::new("cmd-r", Refresh, None),
                KeyBinding::new("cmd-1", GoItems, None),
                KeyBinding::new("cmd-2", GoActivity, None),
                KeyBinding::new("cmd-enter", AllowOnce, Some(APPROVAL_CONTEXT)),
                KeyBinding::new("cmd-backspace", DenyApproval, Some(APPROVAL_CONTEXT)),
            ]);
            let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..ui::integrated_window_options("Windlass shell gallery")
            };
            cx.open_window(options, |window, cx| {
                let gallery = cx.new(|cx| Gallery::new(window, cx));
                let focus = gallery.read(cx).focus.clone();
                focus.focus(window, cx);
                let open = gallery.clone();
                window.defer(cx, move |window, cx| {
                    open.update(cx, |g, cx| g.open_palette(&OpenPalette, window, cx));
                });
                ui::root(gallery, window, cx)
            })
            .detach();
            open_settings(cx);
            cx.activate(true);
        });
}
