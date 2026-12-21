//! The Settings window (ARCHITECTURE.md §7): ⌘, or Dispatcher > Settings…
//!
//! Sections, in order: General (version, manual update check), Daemon
//! (status, start / stop / restart), Browser extension (native host per
//! browser, connection, site access), Use with your agent (MCP config
//! snippets for the developer's own coding agent, external MCP servers),
//! Approvals (standing grants), Advanced ("Show built-in agent") and, last
//! and low-key, the built-in agent, listed only when shown (it is parked,
//! ARCHITECTURE.md §14).
//!
//! Every change is an action through the shared [`Api`], except the
//! daemon's lifecycle and the MCP snippets, which run the bundled
//! `dispatch` ([`daemon`]). Secrets are never drawn: API keys go straight
//! from a masked input to `secret.set`, and the MCP token is masked in the
//! snippet until the user clicks Show.

mod daemon;
pub mod model;
mod update;

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use dispatcher_agent::{
    AgentConfigOutput, CredentialSourceName, CredentialStatusOutput, ProviderCredential,
    config::EFFORTS,
};
use dispatcher_core::{
    action::{ActionError, ErrorCode, SessionGrant},
    actions::{ListGrantsOutput, ListRulesOutput, ResponseView, SendRequestOutput},
    events::Event,
    policy::RuleSource,
};
use futures::{StreamExt as _, future::Either};
use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClipboardItem, Context, Entity, FocusHandle,
    Focusable, Global, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Task, TitlebarOptions, Window, WindowBounds, WindowHandle,
    WindowOptions, div, prelude::FluentBuilder as _, px, size,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use windlass_ui::{
    caption::section_label,
    chip::{Tone, status_dot},
    code::{CodeView, Language},
    settings as settings_frame,
    theme::{self, TextScale as _},
};

use self::{
    daemon::{Control, DaemonInfo},
    model::{BrowserStatus, Domains, HARNESSES, HostStatus, McpServers},
    update::Verdict,
};
use crate::{
    actions::SETTINGS_CONTEXT,
    api::{Api, BackendMode, Target, decode},
    present,
    ui::{
        self, Button, ButtonVariants as _, Checkbox, Disableable as _, IconName, Input, InputEvent,
        InputState, NoticeKind, Root, Select, SelectEvent, SelectState, Sizable as _,
    },
};

/// The daemon's MCP HTTP endpoint (`dispatch daemon run --mcp-http`).
const MCP_HTTP_ADDR: &str = "127.0.0.1:7377";

/// The Chrome Web Store listing (`STORE_EXTENSION_ID`). It opens once the
/// store's review passes; `None` disables the button.
const WEB_STORE_URL: Option<&str> =
    Some("https://chromewebstore.google.com/detail/cjggagjjhddnbcmflnhbbcfefbmchclf");

/// A part of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    General,
    Daemon,
    Browser,
    Mcp,
    Approvals,
    Advanced,
    Agent,
}

impl Section {
    pub const ALL: [Section; 7] = [
        Section::General,
        Section::Daemon,
        Section::Browser,
        Section::Mcp,
        Section::Approvals,
        Section::Advanced,
        Section::Agent,
    ];

    /// `general`, `daemon`, `browser`, `mcp`, `approvals`, `advanced`,
    /// `agent`.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == name)
    }

    fn key(self) -> &'static str {
        match self {
            Section::General => "general",
            Section::Daemon => "daemon",
            Section::Browser => "browser",
            Section::Mcp => "mcp",
            Section::Approvals => "approvals",
            Section::Advanced => "advanced",
            Section::Agent => "agent",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Daemon => "Daemon",
            Section::Browser => "Browser extension",
            Section::Mcp => "Use with your agent",
            Section::Approvals => "Approvals",
            Section::Advanced => "Advanced",
            Section::Agent => "Built-in agent",
        }
    }
}

/// A value read from the backend.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Load<T> {
    #[default]
    Loading,
    Ready(T),
    /// The backend has no such action (a daemon without the module, or an
    /// embedded host for daemon-only state).
    Unavailable,
    Failed(String),
}

impl<T> Load<T> {
    fn from_result(result: Result<T, ActionError>) -> Self {
        match result {
            Ok(value) => Load::Ready(value),
            Err(e) if e.code == ErrorCode::NotFound => Load::Unavailable,
            Err(e) => Load::Failed(present::error_summary(&e)),
        }
    }

    pub fn ready(&self) -> Option<&T> {
        match self {
            Load::Ready(value) => Some(value),
            _ => None,
        }
    }
}

/// The manual update check.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    Done(Verdict),
    Failed(String),
}

/// The open Settings window, so ⌘, focuses it instead of opening another.
#[derive(Default)]
struct SettingsWindow {
    handle: Option<WindowHandle<Root>>,
    /// A window is being opened: a second ⌘, before it exists does nothing.
    opening: bool,
}

impl Global for SettingsWindow {}

/// Opens the Settings window, or brings the open one to the front.
pub fn open(api: Api, cx: &mut App) {
    let dispatch = crate::api::find_dispatch();
    let socket = dispatcher_protocol::DISPATCHER.default_socket_path().ok();
    open_with(api, dispatch, socket, cx);
}

/// [`open`] with the `dispatch` binary and daemon socket given.
pub fn open_with(api: Api, dispatch: Option<PathBuf>, socket: Option<PathBuf>, cx: &mut App) {
    open_at(api, dispatch, socket, Section::General, cx);
}

/// Debug builds only: `DISPATCHER_DEBUG_SETTINGS=<section>` opens Settings
/// on that section at launch (screenshots of the real window).
pub fn open_for_debug(api: &Api, cx: &mut App) {
    if !cfg!(debug_assertions) {
        return;
    }
    let Some(section) = std::env::var("DISPATCHER_DEBUG_SETTINGS")
        .ok()
        .and_then(|name| Section::parse(&name))
    else {
        return;
    };
    let dispatch = crate::api::find_dispatch();
    let socket = dispatcher_protocol::DISPATCHER.default_socket_path().ok();
    open_at(api.clone(), dispatch, socket, section, cx);
}

fn open_at(
    api: Api,
    dispatch: Option<PathBuf>,
    socket: Option<PathBuf>,
    section: Section,
    cx: &mut App,
) {
    if cx.try_global::<SettingsWindow>().is_some_and(|w| w.opening) {
        return;
    }
    let existing = cx.try_global::<SettingsWindow>().and_then(|w| w.handle);
    if let Some(handle) = existing
        && handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    {
        return;
    }
    let bounds = Bounds::centered(None, size(px(880.), px(640.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(640.), px(420.))),
        titlebar: Some(TitlebarOptions {
            title: Some("Dispatcher Settings".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    // Set before the window exists, synchronously.
    cx.set_global(SettingsWindow {
        handle: None,
        opening: true,
    });
    let opened = cx.open_window(options, move |window, cx| {
        let settings = cx.new(|cx| {
            let mut settings = Settings::new(api, dispatch, socket, window, cx);
            settings.show(section, window, cx);
            settings
        });
        let focus = settings.read(cx).focus_handle.clone();
        focus.focus(window, cx);
        ui::root(settings, window, cx)
    });
    cx.spawn(async move |cx| {
        let result = opened.await;
        let handle = match result {
            Ok(handle) => Some(handle),
            Err(e) => {
                eprintln!("dispatcher: cannot open the Settings window: {e}");
                None
            }
        };
        cx.update(|cx| {
            cx.set_global(SettingsWindow {
                handle,
                opening: false,
            })
        });
    })
    .detach();
}

pub struct Settings {
    focus_handle: FocusHandle,
    api: Api,
    /// The bundled `dispatch` (daemon control, MCP snippets).
    dispatch: Option<PathBuf>,
    /// The daemon socket the app uses.
    socket: Option<PathBuf>,
    /// Move the app onto (or off) the daemon after start / stop / restart;
    /// off with `DISPATCHER_NO_DAEMON` (and in tests).
    pub(crate) follow_daemon: bool,
    /// Write preferences to app.json (off in tests).
    pub(crate) persist: bool,
    pub(crate) section: Section,
    pub(crate) update: UpdateState,
    pub(crate) daemon: Load<DaemonInfo>,
    /// A start / stop / restart in flight.
    pub(crate) daemon_busy: Option<Control>,
    /// Stop or Restart clicked once while jobs run: the next click confirms.
    pub(crate) armed: Option<Control>,
    /// The last workspace from app.json, read when the window opens and
    /// on refresh (not every frame).
    last_workspace: Option<String>,
    pub(crate) host: Load<HostStatus>,
    host_busy: bool,
    pub(crate) browser: Load<BrowserStatus>,
    pub(crate) domains: Load<Domains>,
    harness: Entity<SelectState<Vec<&'static str>>>,
    pub(crate) harness_ix: usize,
    pub(crate) http: bool,
    /// The hint (where to paste) and the snippet, unmasked.
    pub(crate) snippet: Load<(Option<String>, String)>,
    /// Bumped by every `load_snippet`: a load that finishes after a newer
    /// one started (the user switched harness) is dropped.
    snippet_gen: u64,
    pub(crate) reveal: bool,
    pub(crate) servers: Load<McpServers>,
    endpoint_listening: Option<bool>,
    pub(crate) grants: Load<Vec<SessionGrant>>,
    pub(crate) rules: Load<ListRulesOutput>,
    pub(crate) credentials: Load<CredentialStatusOutput>,
    agent_config: Option<AgentConfigOutput>,
    model: Entity<InputState>,
    effort: Entity<SelectState<Vec<&'static str>>>,
    /// Every notification shown, for tests.
    pub(crate) notices: Vec<String>,
    tasks: Vec<Task<()>>,
    _events: Task<()>,
}

impl Settings {
    pub fn new(
        api: Api,
        dispatch: Option<PathBuf>,
        socket: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let labels: Vec<&'static str> = HARNESSES.iter().map(|(label, _)| *label).collect();
        let harness = ui::label_select(labels, 0, window, cx);
        cx.subscribe_in(
            &harness,
            window,
            |this, _, event: &SelectEvent<Vec<&'static str>>, window, cx| {
                if let SelectEvent::Confirm(Some(label)) = event
                    && let Some(ix) = HARNESSES.iter().position(|(l, _)| l == label)
                {
                    this.harness_ix = ix;
                    this.load_snippet(window, cx);
                }
            },
        )
        .detach();
        let model = ui::text_input("Model", "", window, cx);
        cx.subscribe_in(&model, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.save_model(window, cx);
            }
        })
        .detach();
        let effort = ui::label_select(EFFORTS.to_vec(), 1, window, cx);
        cx.subscribe_in(
            &effort,
            window,
            |this, _, event: &SelectEvent<Vec<&'static str>>, window, cx| {
                if let SelectEvent::Confirm(Some(value)) = event {
                    this.configure(json!({ "effort": value }), window, cx);
                }
            },
        )
        .detach();
        let events = Self::listen(api.clone(), window, cx);
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            api,
            dispatch,
            socket,
            follow_daemon: !crate::api::no_daemon(),
            persist: !cfg!(test),
            section: Section::General,
            update: UpdateState::Idle,
            daemon: Load::Loading,
            daemon_busy: None,
            armed: None,
            last_workspace: None,
            host: Load::Loading,
            host_busy: false,
            browser: Load::Loading,
            domains: Load::Loading,
            harness,
            harness_ix: 0,
            http: false,
            snippet: Load::Loading,
            snippet_gen: 0,
            reveal: false,
            servers: Load::Loading,
            endpoint_listening: None,
            grants: Load::Loading,
            rules: Load::Loading,
            credentials: Load::Loading,
            agent_config: None,
            model,
            effort,
            notices: Vec::new(),
            tasks: Vec::new(),
            _events: events,
        };
        this.refresh_all(window, cx);
        this
    }

    /// Follows browser events and backend swaps.
    fn listen(api: Api, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let mut changed = api.changed();
                if let Ok(mut stream) = api.subscribe().await {
                    loop {
                        match futures::future::select(stream.next(), &mut changed).await {
                            Either::Left((Some(Ok(Event::BrowserChanged { .. })), _)) => {
                                let alive = this.update_in(cx, |this, window, cx| {
                                    this.load_browser(window, cx);
                                });
                                if alive.is_err() {
                                    return;
                                }
                            }
                            Either::Left((Some(_), _)) => {}
                            Either::Left((None, _)) => {
                                changed.await;
                                break;
                            }
                            Either::Right(_) => break,
                        }
                    }
                } else {
                    changed.await;
                }
                // A new backend: everything may differ.
                if this
                    .update_in(cx, |this, window, cx| this.refresh_all(window, cx))
                    .is_err()
                {
                    return;
                }
            }
        })
    }

    pub(crate) fn refresh_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_daemon(window, cx);
        self.load_host(window, cx);
        self.load_browser(window, cx);
        self.load_snippet(window, cx);
        self.load_servers(window, cx);
        self.probe_endpoint(window, cx);
        self.load_grants(window, cx);
        self.load_rules(window, cx);
        // Keychain lookups only when the user looks at the agent.
        if self.section == Section::Agent {
            self.load_agent(window, cx);
        }
        self.last_workspace = crate::config::last_workspace().map(|p| p.display().to_string());
        cx.notify();
    }

    pub(crate) fn show(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        self.section = section;
        // Cheap reads: show what is true now.
        match section {
            Section::Daemon => self.load_daemon(window, cx),
            Section::Browser => {
                self.load_host(window, cx);
                self.load_browser(window, cx);
            }
            Section::Mcp => {
                self.load_servers(window, cx);
                self.probe_endpoint(window, cx);
            }
            Section::Approvals => {
                self.load_rules(window, cx);
                self.load_grants(window, cx);
            }
            Section::Agent => self.load_agent(window, cx),
            Section::General | Section::Advanced => {}
        }
        cx.notify();
    }

    fn push_task(&mut self, task: Task<()>) {
        self.tasks.retain(|t| !t.is_ready());
        self.tasks.push(task);
    }

    fn notify(&mut self, kind: NoticeKind, message: String, window: &mut Window, cx: &mut App) {
        ui::notify(window, kind, message.clone(), cx);
        self.notices.push(message);
    }

    /// Calls `action` and stores its decoded output with `set`.
    fn load<T: DeserializeOwned + Send + 'static>(
        &mut self,
        action: &str,
        input: Value,
        set: fn(&mut Self, Load<T>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let call = self.api.call::<T>(action, input);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            this.update(cx, |this, cx| {
                set(this, Load::from_result(result));
                cx.notify();
            })
            .ok();
        });
        self.push_task(task);
    }

    /// Runs a mutating `action`, reports a failure, then calls `then`.
    fn mutate(
        &mut self,
        action: &str,
        input: Value,
        success: Option<String>,
        then: fn(&mut Self, &mut Window, &mut Context<Self>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let call = self.api.invoke(action, input);
        let action = action.to_owned();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(_) => {
                        if let Some(message) = success {
                            this.notify(NoticeKind::Success, message, window, cx);
                        }
                    }
                    Err(e) => {
                        let message = format!("{action}: {}", present::error_summary(&e));
                        this.notify(NoticeKind::Error, message, window, cx);
                    }
                }
                then(this, window, cx);
            })
            .ok();
        });
        self.push_task(task);
    }

    // ---- General -----------------------------------------------------------

    /// GitHub's latest release, fetched through an inline `request.send`.
    pub(crate) fn check_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.update == UpdateState::Checking {
            return;
        }
        self.update = UpdateState::Checking;
        cx.notify();
        let api = self.api.clone();
        let send = self.api.invoke("request.send", update::send_input());
        let task = cx.spawn_in(window, async move |this, cx| {
            let result: Result<Verdict, String> = async {
                let sent: SendRequestOutput =
                    decode(send.await.map_err(|e| present::error_summary(&e))?)
                        .map_err(|e| e.message)?;
                if sent.status != 200 {
                    return Err(format!("GitHub answered {}", sent.status));
                }
                let view: ResponseView = api
                    .call(
                        "response.get",
                        json!({ "response_id": sent.response_id, "body": "text" }),
                    )
                    .await
                    .map_err(|e| present::error_summary(&e))?;
                let body = view.body.unwrap_or_default();
                let release = update::parse_release(&body)?;
                Ok(update::verdict(env!("CARGO_PKG_VERSION"), release))
            }
            .await;
            this.update(cx, |this, cx| {
                this.update = match result {
                    Ok(verdict) => UpdateState::Done(verdict),
                    Err(e) => UpdateState::Failed(e),
                };
                cx.notify();
            })
            .ok();
        });
        self.push_task(task);
    }

    // ---- Daemon ------------------------------------------------------------

    pub(crate) fn load_daemon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(exe) = self.dispatch.clone() else {
            self.daemon = Load::Unavailable;
            return;
        };
        let status = daemon::status(&exe, self.socket.as_deref());
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = status.await;
            this.update(cx, |this, cx| {
                this.daemon = match result {
                    Ok(info) => Load::Ready(info),
                    Err(e) => Load::Failed(e),
                };
                cx.notify();
            })
            .ok();
        });
        self.push_task(task);
    }

    /// Starts, stops or restarts the daemon, then moves the app onto (or
    /// off) it, unless `DISPATCHER_NO_DAEMON` pins the app to an embedded
    /// host. Stop and Restart cancel running jobs, so with jobs running the
    /// first click only warns and the second confirms.
    pub(crate) fn control_daemon(
        &mut self,
        what: Control,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(exe) = self.dispatch.clone() else {
            return;
        };
        if self.daemon_busy.is_some() {
            return;
        }
        let jobs = self
            .daemon
            .ready()
            .filter(|i| i.running)
            .map_or(0, |i| i.jobs_running);
        if what != Control::Start && jobs > 0 && self.armed != Some(what) {
            self.armed = Some(what);
            let message = format!(
                "{jobs} running job(s) will be cancelled. Click {} again to confirm.",
                capitalize(what.verb())
            );
            self.notify(NoticeKind::Warning, message, window, cx);
            cx.notify();
            return;
        }
        self.armed = None;
        self.daemon_busy = Some(what);
        cx.notify();
        let target = self.follow_daemon.then(|| match what {
            Control::Stop => Target::Embedded {
                reason: "the daemon was stopped from Settings".into(),
            },
            Control::Start | Control::Restart => Target::Daemon { start: false },
        });
        let done = spawn_control(&exe, self.socket.as_deref(), what, self.api.clone(), target);
        let task = cx.spawn_in(window, async move |this, cx| {
            let (result, moved) = done
                .await
                .unwrap_or_else(|_| (Err("the daemon control thread stopped".to_owned()), None));
            this.update_in(cx, |this, window, cx| {
                this.daemon_busy = None;
                match (result, moved) {
                    (Err(e), _) => {
                        let message = format!("Cannot {} the daemon: {e}", what.verb());
                        this.notify(NoticeKind::Error, message, window, cx);
                    }
                    (Ok(_), Some(Err(e))) => {
                        let message =
                            format!("The daemon changed but the app could not follow: {e}");
                        this.notify(NoticeKind::Warning, message, window, cx);
                    }
                    (Ok(out), _) => {
                        this.notify(NoticeKind::Success, capitalize(&out), window, cx);
                    }
                }
                this.load_daemon(window, cx);
                cx.notify();
            })
            .ok();
        });
        self.push_task(task);
    }

    /// Moves the app onto a daemon that runs while the app is embedded (it
    /// was started again by something else, such as the browser's native
    /// host, after Stop).
    pub(crate) fn use_daemon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reconnect = self.api.reconnect(Target::Daemon { start: false });
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = reconnect.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => this.notify(
                        NoticeKind::Success,
                        "The app now uses the daemon".into(),
                        window,
                        cx,
                    ),
                    Err(e) => this.notify(
                        NoticeKind::Error,
                        format!("Cannot connect to the daemon: {e}"),
                        window,
                        cx,
                    ),
                }
                cx.notify();
            })
            .ok();
        });
        self.push_task(task);
    }

    // ---- Browser -----------------------------------------------------------

    pub(crate) fn load_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load(
            "browser.host.status",
            json!({}),
            |this, v| this.host = v,
            window,
            cx,
        );
    }

    pub(crate) fn load_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load(
            "browser.status",
            json!({}),
            |this, v| this.browser = v,
            window,
            cx,
        );
        self.load(
            "browser.domains",
            json!({}),
            |this, v| this.domains = v,
            window,
            cx,
        );
    }

    /// `browser.host.install` (or `uninstall`) for `browsers` (empty: the
    /// action's default).
    pub(crate) fn host_action(
        &mut self,
        install: bool,
        browsers: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host_busy {
            return;
        }
        self.host_busy = true;
        let (action, done) = if install {
            ("browser.host.install", "Native host installed")
        } else {
            ("browser.host.uninstall", "Native host removed")
        };
        self.mutate(
            action,
            json!({ "browsers": browsers }),
            Some(done.to_owned()),
            |this, window, cx| {
                this.host_busy = false;
                this.load_host(window, cx);
            },
            window,
            cx,
        );
    }

    /// Revokes one per-domain permission.
    pub(crate) fn revoke_domain(
        &mut self,
        action: &'static str,
        domain: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mutate(
            action,
            json!({ "domain": domain }),
            Some(format!("Revoked for {domain}")),
            |this, window, cx| this.load_browser(window, cx),
            window,
            cx,
        );
    }

    // ---- MCP ---------------------------------------------------------------

    pub(crate) fn load_snippet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.snippet_gen += 1;
        let generation = self.snippet_gen;
        let Some(exe) = self.dispatch.clone() else {
            self.snippet = Load::Unavailable;
            return;
        };
        self.reveal = false;
        // Loading until this snippet answers: never the previous agent's.
        self.snippet = Load::Loading;
        let client = HARNESSES[self.harness_ix.min(HARNESSES.len() - 1)].1;
        let run = daemon::mcp_config(&exe, self.socket.as_deref(), client, self.http);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = run.await;
            this.update(cx, |this, cx| {
                if this.snippet_gen != generation {
                    return;
                }
                this.snippet = match result {
                    Ok(snippet) => Load::Ready(snippet),
                    Err(e) => Load::Failed(e),
                };
                cx.notify();
            })
            .ok();
        });
        self.push_task(task);
    }

    fn copy_snippet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Load::Ready((_, text)) = &self.snippet {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            let label = HARNESSES[self.harness_ix].0;
            self.notify(
                NoticeKind::Success,
                format!("Copied the {label} config"),
                window,
                cx,
            );
        }
    }

    pub(crate) fn load_servers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load(
            "mcp.servers",
            json!({}),
            |this, v| this.servers = v,
            window,
            cx,
        );
    }

    fn reload_servers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mutate(
            "mcp.reload",
            json!({}),
            Some("Reloaded mcp.toml".into()),
            |this, window, cx| this.load_servers(window, cx),
            window,
            cx,
        );
    }

    /// Whether something listens on the MCP HTTP address.
    fn probe_endpoint(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (tx, rx) = futures::channel::oneshot::channel();
        let spawned = std::thread::Builder::new()
            .name("dispatcher-probe".into())
            .spawn(move || {
                let listening = MCP_HTTP_ADDR.parse().is_ok_and(|addr| {
                    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
                });
                let _ = tx.send(listening);
            });
        if spawned.is_err() {
            return;
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            let listening = rx.await.ok();
            this.update(cx, |this, cx| {
                this.endpoint_listening = listening;
                cx.notify();
            })
            .ok();
        });
        self.push_task(task);
    }

    // ---- Approvals ---------------------------------------------------------

    pub(crate) fn load_grants(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load::<ListGrantsOutput>(
            "approval.grants",
            json!({}),
            |this, v| {
                this.grants = match v {
                    Load::Ready(out) => Load::Ready(out.grants),
                    Load::Loading => Load::Loading,
                    Load::Unavailable => Load::Unavailable,
                    Load::Failed(e) => Load::Failed(e),
                }
            },
            window,
            cx,
        );
    }

    pub(crate) fn load_rules(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load(
            "policy.rules",
            json!({}),
            |this, v| this.rules = v,
            window,
            cx,
        );
    }

    pub(crate) fn remove_rule(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.mutate(
            "policy.remove",
            json!({ "id": id }),
            Some("Rule removed".into()),
            |this, window, cx| this.load_rules(window, cx),
            window,
            cx,
        );
    }

    pub(crate) fn revoke_grant(
        &mut self,
        grant_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mutate(
            "approval.revoke",
            json!({ "grant_id": grant_id }),
            Some("Grant revoked".into()),
            |this, window, cx| this.load_grants(window, cx),
            window,
            cx,
        );
    }

    // ---- Built-in agent ----------------------------------------------------

    pub(crate) fn load_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load(
            "agent.credential_status",
            json!({}),
            |this, v| this.credentials = v,
            window,
            cx,
        );
        let get = self
            .api
            .call::<AgentConfigOutput>("agent.config", json!({}));
        let task = cx.spawn_in(window, async move |this, cx| {
            if let Ok(out) = get.await {
                this.update_in(cx, |this, window, cx| this.show_config(out, window, cx))
                    .ok();
            }
        });
        self.push_task(task);
    }

    fn show_config(&mut self, out: AgentConfigOutput, window: &mut Window, cx: &mut Context<Self>) {
        let model = out
            .config
            .model_for(out.config.provider)
            .unwrap_or_default();
        self.model
            .update(cx, |m, cx| m.set_value(model, window, cx));
        if let Some(ix) = EFFORTS.iter().position(|e| *e == out.config.effort) {
            self.effort.update(cx, |s, cx| {
                s.set_selected_index(Some(ui::IndexPath::default().row(ix)), window, cx);
            });
        }
        self.agent_config = Some(out);
        cx.notify();
    }

    fn save_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx).value().trim().to_owned();
        let current = self
            .agent_config
            .as_ref()
            .and_then(|c| c.config.model_for(c.config.provider));
        if model.is_empty() || current.as_deref() == Some(model.as_str()) {
            return;
        }
        self.configure(json!({ "model": model }), window, cx);
    }

    fn configure(&mut self, patch: Value, window: &mut Window, cx: &mut Context<Self>) {
        let call = self.api.call::<AgentConfigOutput>("agent.configure", patch);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(out) => this.show_config(out, window, cx),
                Err(e) => {
                    let message = format!(
                        "Cannot change the agent settings: {}",
                        present::error_summary(&e)
                    );
                    this.notify(NoticeKind::Error, message, window, cx);
                }
            })
            .ok();
        });
        self.push_task(task);
    }

    /// Asks for `provider`'s API key in a masked dialog; it goes straight to
    /// `secret.set` and is never shown.
    fn prompt_key(
        &mut self,
        provider: &ProviderCredential,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let location = serde_json::to_value(&provider.secret).unwrap_or(Value::Null);
        let label = provider_label(provider);
        let this = cx.weak_entity();
        let on_save: ui::OnSave = Rc::new(move |key, window, cx| {
            let location = location.clone();
            this.update(cx, |this, cx| this.save_key(location, key, window, cx))
                .ok();
        });
        let hint = format!(
            "Stored in the keychain (service dispatcher:{}, account {}/{}). The agent reads it before {}.",
            provider.secret.workspace_id,
            provider.secret.environment,
            provider.secret.name,
            provider.env_var,
        );
        ui::open_secret_dialog(
            format!("Set {label} API key").into(),
            hint.into(),
            // A fresh input per dialog: no key outlives it or reaches
            // another provider's Save.
            ui::masked_input("API key", window, cx),
            on_save,
            window,
            cx,
        );
    }

    pub(crate) fn save_key(
        &mut self,
        location: Value,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = key.trim().to_owned();
        if key.is_empty() {
            return;
        }
        let mut input = location;
        input["value"] = Value::String(key);
        self.mutate(
            "secret.set",
            input,
            Some("API key saved to the keychain".into()),
            |this, window, cx| this.load_agent(window, cx),
            window,
            cx,
        );
    }

    pub(crate) fn remove_key(
        &mut self,
        location: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mutate(
            "secret.delete",
            location,
            Some("API key removed from the keychain".into()),
            |this, window, cx| this.load_agent(window, cx),
            window,
            cx,
        );
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// What a daemon start / stop / restart did, and whether the app followed.
type ControlOutcome = (Result<String, String>, Option<Result<(), String>>);

/// Runs `what`, then moves the app to `target`, on a thread of its own:
/// closing Settings half-way must not leave the main window on a dead
/// client, so nothing here belongs to the Settings entity. The receiver
/// only reports back.
fn spawn_control(
    exe: &Path,
    socket: Option<&Path>,
    what: Control,
    api: Api,
    target: Option<Target>,
) -> futures::channel::oneshot::Receiver<ControlOutcome> {
    let (tx, rx) = futures::channel::oneshot::channel();
    let run = daemon::control(exe, socket, what);
    let spawned = std::thread::Builder::new()
        .name("dispatcher-daemon-control".into())
        .spawn(move || {
            let outcome = futures::executor::block_on(async move {
                let result = run.await;
                let moved = match (&result, target) {
                    (Ok(_), Some(target)) => Some(api.reconnect(target).await),
                    _ => None,
                };
                (result, moved)
            });
            let _ = tx.send(outcome);
        });
    if let Err(e) = spawned {
        eprintln!("dispatcher: cannot control the daemon: {e}");
    }
    rx
}

fn provider_label(p: &ProviderCredential) -> &'static str {
    match p.provider {
        dispatcher_agent::config::ProviderKind::Anthropic => "Anthropic",
        dispatcher_agent::config::ProviderKind::OpenaiCompat => "OpenAI-compatible",
    }
}

fn source_label(p: &ProviderCredential) -> String {
    match p.source {
        CredentialSourceName::Keychain => "Keychain".to_owned(),
        CredentialSourceName::Environment => format!("Environment ({})", p.env_var),
        CredentialSourceName::AntCli => "`ant auth login`".to_owned(),
        CredentialSourceName::None if p.ready => "None needed (local server)".to_owned(),
        CredentialSourceName::None => "Not set".to_owned(),
    }
}

/// `<config dir>/dispatcher/app.json`.
fn app_config_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("dispatcher").join("app.json"))
}

// ---- Rendering -------------------------------------------------------------
//
// The frame, nav, section headers and rows are the Windlass shell's
// (`windlass_ui::settings`); only what Dispatcher alone shows is drawn here.

/// A quiet line of text under a section's rows.
fn note(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .pt(theme::SPACE_8)
        .text_caption()
        .text_color(theme::TEXT_3)
        .child(text.into())
}

/// A failure line.
fn error_line(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .pt(theme::SPACE_8)
        .text_color(theme::DANGER)
        .child(text.into())
}

/// A sub-heading inside a section (mono uppercase caption).
fn subheading(text: &'static str) -> gpui::Div {
    div()
        .pt(theme::SPACE_20)
        .pb(theme::SPACE_6)
        .child(section_label(text))
}

/// A dot and a word: running, connected, listening.
fn lamp(tone: Tone, text: impl Into<SharedString>) -> gpui::Div {
    ui::h_flex()
        .gap(theme::SPACE_6)
        .min_w_0()
        .child(status_dot(tone))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(theme::TEXT_2)
                .child(text.into()),
        )
}

/// A highlighted box above the rows (the daemon is outdated, the file
/// changed): text, then its one action.
fn banner(tone: Tone, text: impl Into<SharedString>, action: impl IntoElement) -> AnyElement {
    let (bg, border, fg) = tone.soft();
    ui::h_flex()
        .w_full()
        .mb(theme::SPACE_12)
        .px(theme::SPACE_12)
        .py(theme::SPACE_10)
        .gap(theme::SPACE_12)
        .rounded(theme::RADIUS)
        .border_1()
        .border_color(border)
        .bg(bg)
        .child(div().flex_1().text_color(fg).child(text.into()))
        .child(action)
        .into_any_element()
}

/// A status line for a value still loading or unavailable.
fn load_note<T>(load: &Load<T>, unavailable: &str) -> Option<AnyElement> {
    match load {
        Load::Ready(_) => None,
        Load::Loading => Some(note("Loading…").into_any_element()),
        Load::Unavailable => Some(note(unavailable.to_owned()).into_any_element()),
        Load::Failed(e) => Some(error_line(e.clone()).into_any_element()),
    }
}

/// `Some(path)` as a [`PathBuf`] for a path row.
fn some_path(path: Option<&str>) -> Option<PathBuf> {
    path.map(PathBuf::from)
}

impl Settings {
    fn description(section: Section) -> &'static str {
        match section {
            Section::General => "Version, updates and the files the app keeps.",
            Section::Daemon => {
                "One background process serves the app, the CLI and MCP clients, so approvals, \
                 sends and jobs are shared between them."
            }
            Section::Browser => {
                "The extension lets Dispatcher capture requests, sync cookies and send from inside \
                 your browser. It talks to the daemon through a small native-messaging host."
            }
            Section::Mcp => {
                "Connect your own coding agent (Claude Code, Codex, Grok Build, Cursor, …) to \
                 Dispatcher over MCP. It gets the same actions as the app, and its writes wait for \
                 your approval here."
            }
            Section::Approvals => {
                "Agents and MCP clients are asked before they act, unless a rule allows it. The \
                 first matching rule decides; a workspace's dispatcher.policy.toml can only make a \
                 decision stricter."
            }
            Section::Advanced => {
                "Parked features: off by default, because Dispatcher is the API tool your own \
                 coding agent uses, not another agent."
            }
            Section::Agent => {
                "Optional. Dispatcher doesn't need it; most people connect their own agent instead \
                 (Use with your agent). It needs a provider key, which is never shown here."
            }
        }
    }

    fn render_nav(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let shown = crate::app::agent_shown(cx);
        Section::ALL
            .into_iter()
            .filter(|s| *s != Section::Agent || shown)
            .map(|section| {
                let owner = cx.weak_entity();
                settings_frame::nav_item(
                    SharedString::from(format!("nav-{}", section.key())),
                    section.title(),
                    section == self.section,
                    move |window, cx| {
                        owner
                            .update(cx, |this, cx| this.show(section, window, cx))
                            .ok();
                    },
                )
                .into_any_element()
            })
            .collect()
    }

    fn render_general(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let build = dispatcher_protocol::BuildInfo::current_for(&dispatcher_protocol::DISPATCHER);
        let backend = match self.api.mode() {
            BackendMode::Daemon => "the daemon",
            BackendMode::Embedded => "embedded (in this process)",
        };
        let checking = self.update == UpdateState::Checking;
        let update_text: SharedString = match &self.update {
            UpdateState::Idle => {
                "Dispatcher only checks when you click. The check asks api.github.com for the \
                 latest release."
                    .into()
            }
            UpdateState::Checking => "Checking…".into(),
            UpdateState::Done(Verdict::UpToDate) => {
                format!("You're up to date ({}).", env!("CARGO_PKG_VERSION")).into()
            }
            UpdateState::Done(Verdict::Ahead) => {
                "This build is newer than the latest release.".into()
            }
            UpdateState::Done(Verdict::Available(release)) => {
                format!("Dispatcher {} is available.", release.version).into()
            }
            UpdateState::Failed(e) => format!("Cannot check: {e}").into(),
        };
        let mut out = vec![
            settings_frame::row(
                "Version",
                None,
                settings_frame::value_text(format!("{} ({})", build.version, build.build_id)),
            )
            .into_any_element(),
            settings_frame::row("Actions run in", None, settings_frame::value_text(backend))
                .into_any_element(),
            settings_frame::row(
                "Updates",
                Some(update_text),
                Button::new("check-updates")
                    .small()
                    .outline()
                    .label("Check for updates")
                    .disabled(checking)
                    .on_click(cx.listener(|this, _, window, cx| this.check_updates(window, cx))),
            )
            .into_any_element(),
        ];
        if let UpdateState::Done(Verdict::Available(release)) = &self.update {
            let download = release.dmg.clone().unwrap_or_else(|| release.page.clone());
            out.push(
                settings_frame::row(
                    "Upgrade",
                    Some(update::BREW_UPGRADE.into()),
                    ui::h_flex()
                        .gap(theme::SPACE_6)
                        .child(
                            Button::new("copy-brew")
                                .xsmall()
                                .ghost()
                                .label("Copy")
                                .on_click(|_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        update::BREW_UPGRADE.to_owned(),
                                    ));
                                }),
                        )
                        .child(
                            Button::new("download-dmg")
                                .xsmall()
                                .primary()
                                .label(if release.dmg.is_some() {
                                    "Download DMG"
                                } else {
                                    "Release page"
                                })
                                .on_click(move |_, _, cx| cx.open_url(&download)),
                        ),
                )
                .into_any_element(),
            );
        }
        out.push(
            settings_frame::path_row(
                "general-last-workspace",
                "Last workspace",
                None,
                some_path(self.last_workspace.as_deref()),
            )
            .into_any_element(),
        );
        out.push(
            settings_frame::path_row(
                "general-app-config",
                "App settings file",
                None,
                app_config_path(),
            )
            .into_any_element(),
        );
        out
    }

    fn render_daemon(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.dispatch.is_none() {
            return vec![
                note(
                    "No `dispatch` binary was found next to the app or on PATH, so the daemon \
                     can't be managed from here.",
                )
                .into_any_element(),
            ];
        }
        let mut out = Vec::new();
        if let Some(n) = load_note(&self.daemon, "") {
            out.push(n);
        }
        let busy = self.daemon_busy;
        let info = self.daemon.ready().cloned();
        let running = info.as_ref().is_some_and(|i| i.running);
        if let Some(info) = &info
            && info.running
            && info.outdated()
        {
            out.push(banner(
                Tone::Accent,
                "The daemon runs an older build than this app. Restart it to finish updating \
                 (running jobs are cancelled).",
                Button::new("restart-update")
                    .small()
                    .primary()
                    .label("Restart to finish updating")
                    .disabled(busy.is_some())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.control_daemon(Control::Restart, window, cx)
                    })),
            ));
        }
        let status: AnyElement = match (&info, busy) {
            (_, Some(what)) => lamp(Tone::Accent, what.progress()).into_any_element(),
            (Some(info), None) => {
                let (tone, text) = match &info.server {
                    Some(server) if info.running => {
                        (Tone::Success, format!("Running (pid {})", server.pid))
                    }
                    _ => (Tone::Neutral, "Stopped".to_owned()),
                };
                lamp(tone, text).into_any_element()
            }
            (None, None) => settings_frame::value_text("…").into_any_element(),
        };
        out.push(settings_frame::row("Status", None, status).into_any_element());
        if let Some(info) = info.as_ref().filter(|i| i.running) {
            let text = |label: &'static str, value: String| {
                settings_frame::row(label, None, settings_frame::value_text(value))
                    .into_any_element()
            };
            out.push(text("Version", info.build_label().unwrap_or_default()));
            out.push(
                settings_frame::path_row(
                    "daemon-exe",
                    "Executable",
                    None,
                    info.server.as_ref().and_then(|s| s.exe.clone()),
                )
                .into_any_element(),
            );
            out.push(text("Uptime", model::uptime(info.uptime_ms)));
            out.push(text("Clients", format!("{} connected", info.clients)));
            out.push(text(
                "Workspaces",
                info.open_workspaces
                    .map_or_else(|| "unknown".to_owned(), |n| format!("{n} open")),
            ));
            out.push(text("Jobs", format!("{} running", info.jobs_running)));
        }
        if let Some(info) = &info {
            if info.socket.is_some() {
                out.push(
                    settings_frame::path_row("daemon-socket", "Socket", None, info.socket.clone())
                        .into_any_element(),
                );
            }
            if info.log.is_some() {
                out.push(
                    settings_frame::path_row("daemon-log", "Logs", None, info.log.clone())
                        .into_any_element(),
                );
            }
        }
        let mode = match self.api.mode() {
            BackendMode::Daemon => "Uses the daemon.".to_owned(),
            BackendMode::Embedded => format!(
                "Runs actions in-process ({}).",
                self.api.note().trim_start_matches("embedded: ")
            ),
        };
        let offer_daemon = self.follow_daemon
            && self.api.mode() == BackendMode::Embedded
            && info.as_ref().is_some_and(|i| i.running);
        out.push(
            settings_frame::row(
                "This app",
                Some(mode.into()),
                div().when(offer_daemon, |el| {
                    el.child(
                        Button::new("use-daemon")
                            .small()
                            .outline()
                            .label("Use daemon")
                            .tooltip("A daemon is running again; move this app onto it")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.use_daemon(window, cx)),
                            ),
                    )
                }),
            )
            .into_any_element(),
        );
        out.push(
            ui::h_flex()
                .gap(theme::SPACE_8)
                .pt(theme::SPACE_12)
                .border_t_1()
                .border_color(theme::HAIRLINE_SOFT)
                .child(
                    Button::new("daemon-start")
                        .small()
                        .outline()
                        .label("Start")
                        .disabled(running || busy.is_some())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.control_daemon(Control::Start, window, cx)
                        })),
                )
                .child(
                    Button::new("daemon-stop")
                        .small()
                        .outline()
                        .when(self.armed == Some(Control::Stop), |b| b.danger())
                        .label(if self.armed == Some(Control::Stop) {
                            "Stop and cancel jobs"
                        } else {
                            "Stop"
                        })
                        .disabled(!running || busy.is_some())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.control_daemon(Control::Stop, window, cx)
                        })),
                )
                .child(
                    Button::new("daemon-restart")
                        .small()
                        .outline()
                        .when(self.armed == Some(Control::Restart), |b| b.danger())
                        .label(if self.armed == Some(Control::Restart) {
                            "Restart and cancel jobs"
                        } else {
                            "Restart"
                        })
                        .disabled(!running || busy.is_some())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.control_daemon(Control::Restart, window, cx)
                        })),
                )
                .child(div().flex_1())
                .child(
                    Button::new("daemon-refresh")
                        .small()
                        .ghost()
                        .icon(IconName::RefreshCw)
                        .label("Refresh")
                        .on_click(cx.listener(|this, _, window, cx| this.load_daemon(window, cx))),
                )
                .into_any_element(),
        );
        out
    }

    fn render_browser(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        // Connection.
        let connection: AnyElement = match &self.browser {
            Load::Ready(status) => {
                let text = if status.connected {
                    let peer = status
                        .peers
                        .first()
                        .map(|p| format!(" (extension {})", p.version))
                        .unwrap_or_default();
                    format!("Connected{peer}")
                } else {
                    status
                        .hint
                        .as_deref()
                        .map_or_else(|| "Not connected".to_owned(), capitalize)
                };
                let tone = if status.connected {
                    Tone::Success
                } else {
                    Tone::Neutral
                };
                lamp(tone, text).into_any_element()
            }
            other => load_note(other, "This backend has no browser bridge.")
                .unwrap_or_else(|| div().into_any_element()),
        };
        out.push(settings_frame::row("Extension", None, connection).into_any_element());
        out.push(
            settings_frame::row(
                "Get it",
                Some("Install the extension from the Chrome Web Store.".into()),
                Button::new("web-store")
                    .small()
                    .outline()
                    .icon(IconName::ExternalLink)
                    .label(if WEB_STORE_URL.is_some() {
                        "Chrome Web Store"
                    } else {
                        "Chrome Web Store (soon)"
                    })
                    .disabled(WEB_STORE_URL.is_none())
                    .on_click(|_, _, cx| {
                        if let Some(url) = WEB_STORE_URL {
                            cx.open_url(url);
                        }
                    }),
            )
            .into_any_element(),
        );

        // Native host per browser.
        out.push(subheading("Native host").into_any_element());
        if let Some(n) = load_note(&self.host, "This backend can't manage the native host.") {
            out.push(n);
        }
        if let Some(host) = self.host.ready().cloned() {
            let busy = self.host_busy;
            if !host.supported {
                out.push(
                    note("This platform isn't supported yet (macOS and Linux are).")
                        .into_any_element(),
                );
            } else {
                for b in &host.browsers {
                    let name = b.browser.clone();
                    let tone = match (b.installed, b.needs_repair) {
                        (true, true) => Tone::Accent,
                        (true, false) => Tone::Success,
                        _ => Tone::Neutral,
                    };
                    let mut actions = ui::h_flex()
                        .gap(theme::SPACE_6)
                        .child(lamp(tone, b.state()));
                    if host.can_install && (b.detected || b.installed) {
                        let install_name = name.clone();
                        actions = actions.child(
                            Button::new(SharedString::from(format!("install-{name}")))
                                .xsmall()
                                .outline()
                                .label(match (b.installed, b.needs_repair) {
                                    (true, true) => "Repair",
                                    (true, false) => "Reinstall",
                                    _ => "Install",
                                })
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.host_action(true, vec![install_name.clone()], window, cx)
                                })),
                        );
                    }
                    if b.installed {
                        let remove_name = name.clone();
                        actions = actions.child(
                            Button::new(SharedString::from(format!("uninstall-{name}")))
                                .xsmall()
                                .ghost()
                                .label("Uninstall")
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.host_action(false, vec![remove_name.clone()], window, cx)
                                })),
                        );
                    }
                    out.push(
                        settings_frame::row(
                            b.label.clone(),
                            b.problem.clone().map(SharedString::from),
                            actions,
                        )
                        .into_any_element(),
                    );
                }
                if let Some(exe) = host.wrapper_exe.clone().or(host.dispatch_exe.clone()) {
                    out.push(
                        settings_frame::path_row(
                            "host-runs",
                            "Runs",
                            None,
                            Some(PathBuf::from(exe)),
                        )
                        .into_any_element(),
                    );
                }
                if let Some(problem) = host.install_problem.clone() {
                    out.push(
                        div()
                            .pt(theme::SPACE_8)
                            .text_color(theme::ACCENT)
                            .child(problem)
                            .into_any_element(),
                    );
                } else if !host.can_install {
                    out.push(
                        note(
                            "This backend doesn't know which `dispatch` to install; run \
                             `dispatch browser install` in a terminal.",
                        )
                        .into_any_element(),
                    );
                }
            }
        }

        // Site access.
        out.push(subheading("Site access").into_any_element());
        if let Some(n) = load_note(&self.domains, "This backend has no browser bridge.") {
            out.push(n);
        }
        if let Some(domains) = self.domains.ready().cloned() {
            let entries: Vec<_> = domains
                .domains
                .iter()
                .filter(|d| !d.grants().is_empty())
                .cloned()
                .collect();
            if entries.is_empty() {
                out.push(
                    note(
                        "No site has browser access. Allow it per site from the extension's \
                         popup or with `dispatch browser cookies|in-page|agents allow`.",
                    )
                    .into_any_element(),
                );
            }
            for entry in entries {
                let chips = entry.grants().into_iter().map(|grant| {
                    let domain = entry.domain.clone();
                    Button::new(SharedString::from(format!(
                        "revoke-{}-{}",
                        entry.domain, grant.revoke
                    )))
                    .xsmall()
                    .outline()
                    .icon(IconName::Close)
                    .label(grant.label)
                    .tooltip(format!("Revoke {} for {}", grant.label, entry.domain))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.revoke_domain(grant.revoke, domain.clone(), window, cx)
                    }))
                });
                out.push(
                    settings_frame::row(
                        entry.domain.clone(),
                        None,
                        ui::h_flex().gap(theme::SPACE_4).flex_wrap().children(chips),
                    )
                    .into_any_element(),
                );
            }
        }
        out
    }

    fn render_mcp(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let http = self.http;
        let reveal = self.reveal;
        let has_token =
            http && matches!(&self.snippet, Load::Ready((_, t)) if t.contains("Bearer "));
        let mut out = vec![
            settings_frame::row(
                "Your agent",
                Some("The config snippet for the coding agent you use.".into()),
                div()
                    .min_w(px(170.))
                    .child(Select::new(&self.harness).small()),
            )
            .into_any_element(),
            settings_frame::row(
                "Transport",
                Some("stdio starts `dispatch mcp`; HTTP uses the daemon's endpoint.".into()),
                Checkbox::new("mcp-http")
                    .label("HTTP (daemon endpoint)")
                    .checked(http)
                    .on_click(cx.listener(|this, checked: &bool, window, cx| {
                        this.http = *checked;
                        this.load_snippet(window, cx);
                    })),
            )
            .into_any_element(),
        ];
        match &self.snippet {
            Load::Ready((hint, text)) => {
                let shown = if reveal {
                    text.clone()
                } else {
                    model::mask_bearer(text)
                };
                out.push(
                    ui::v_flex()
                        .w_full()
                        .pt(theme::SPACE_12)
                        .gap(theme::SPACE_8)
                        .border_t_1()
                        .border_color(theme::HAIRLINE_SOFT)
                        .children(
                            hint.clone()
                                .map(|h| div().text_caption().text_color(theme::TEXT_3).child(h)),
                        )
                        // The copy button below copies the unmasked text.
                        .child(
                            CodeView::new("mcp-snippet", shown)
                                .language(Language::Json)
                                .copy_button(false)
                                .framed()
                                .max_h(px(220.)),
                        )
                        .into_any_element(),
                );
            }
            other => {
                if let Some(n) =
                    load_note(other, "No `dispatch` binary found to render the config.")
                {
                    out.push(n);
                }
            }
        }
        out.push(
            ui::h_flex()
                .gap(theme::SPACE_8)
                .pt(theme::SPACE_8)
                .child(
                    Button::new("copy-snippet")
                        .small()
                        .primary()
                        .icon(IconName::Copy)
                        .label(if has_token {
                            "Copy (includes token)"
                        } else {
                            "Copy"
                        })
                        .disabled(self.snippet.ready().is_none())
                        .on_click(cx.listener(|this, _, window, cx| this.copy_snippet(window, cx))),
                )
                .when(has_token, |el| {
                    el.child(
                        Button::new("reveal-token")
                            .small()
                            .ghost()
                            .icon(if reveal {
                                IconName::EyeOff
                            } else {
                                IconName::Eye
                            })
                            .label(if reveal { "Hide token" } else { "Show token" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reveal = !this.reveal;
                                cx.notify();
                            })),
                    )
                })
                .into_any_element(),
        );

        let endpoint = format!("http://{MCP_HTTP_ADDR}/mcp");
        let (tone, listening) = match self.endpoint_listening {
            Some(true) => (Tone::Success, "listening"),
            Some(false) => (Tone::Neutral, "not running"),
            None => (Tone::Neutral, "checking…"),
        };
        out.push(subheading("HTTP endpoint").into_any_element());
        out.push(
            settings_frame::row("Endpoint", Some(endpoint.into()), lamp(tone, listening))
                .into_any_element(),
        );
        if self.endpoint_listening == Some(false) {
            out.push(note("Start it with `dispatch daemon run --mcp-http`.").into_any_element());
        }
        out.push(
            settings_frame::row(
                "Token",
                Some(
                    "Kept in mcp-token next to the daemon socket. It appears in the HTTP snippet, \
                     masked until you click Show token."
                        .into(),
                ),
                div(),
            )
            .into_any_element(),
        );

        out.push(subheading("External MCP servers").into_any_element());
        out.push(
            note("Servers from mcp.toml whose tools Dispatcher imports as mcp.<server>.<tool> actions.")
                .pt(px(0.))
                .pb(theme::SPACE_8)
                .into_any_element(),
        );
        if let Some(n) = load_note(
            &self.servers,
            "External servers run in the daemon; start it to use them.",
        ) {
            out.push(n);
        }
        if let Some(servers) = self.servers.ready().cloned() {
            if servers.servers.is_empty() {
                out.push(
                    settings_frame::row(
                        "Servers",
                        Some("Add one with `dispatch mcp add`.".into()),
                        settings_frame::value_text("none"),
                    )
                    .into_any_element(),
                );
            }
            for server in &servers.servers {
                let tone = match server.status.as_str() {
                    "ready" => Tone::Success,
                    "failed" => Tone::Danger,
                    _ => Tone::Neutral,
                };
                let detail = match (&server.error, server.status.as_str()) {
                    (Some(e), _) => format!("{}: {e}", server.status),
                    (None, "ready") => format!("ready, {} tools", server.tool_count),
                    (None, s) => s.to_owned(),
                };
                out.push(
                    settings_frame::row(
                        server.name.clone(),
                        server.kind.clone().map(SharedString::from),
                        lamp(tone, detail),
                    )
                    .into_any_element(),
                );
            }
            if servers.config_path.is_some() {
                out.push(
                    settings_frame::path_row(
                        "mcp-config",
                        "Config",
                        None,
                        some_path(servers.config_path.as_deref()),
                    )
                    .into_any_element(),
                );
            }
            out.push(
                ui::h_flex()
                    .pt(theme::SPACE_8)
                    .child(
                        Button::new("mcp-reload")
                            .small()
                            .outline()
                            .icon(IconName::RefreshCw)
                            .label("Reload")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.reload_servers(window, cx)),
                            ),
                    )
                    .into_any_element(),
            );
        }
        out
    }

    fn render_approvals(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = vec![
            note(
                "Add rules with `dispatch approvals rules add`, try them with `dispatch approvals \
                 rules test`.",
            )
            .pt(px(0.))
            .pb(theme::SPACE_8)
            .into_any_element(),
        ];
        out.push(subheading("Rules").into_any_element());
        if let Some(n) = load_note(&self.rules, "This backend has no approval rules.") {
            out.push(n);
        }
        if let Some(rules) = self.rules.ready().cloned() {
            if rules.path.is_some() {
                out.push(
                    settings_frame::path_row(
                        "policy-file",
                        "Policy file",
                        None,
                        some_path(rules.path.as_deref()),
                    )
                    .into_any_element(),
                );
            }
            if let Some(e) = rules.error.clone() {
                out.push(banner(
                    Tone::Danger,
                    format!(
                        "policy.toml is invalid, so agents are asked for everything until you \
                         fix it: {e}"
                    ),
                    div(),
                ));
            }
            for rule in rules.rules {
                let removable = rule.source == RuleSource::User;
                let id = rule.id.clone();
                let mut what = format!("{}  {}", rule.decision, rule.when);
                if !rule.definition.allow_session {
                    what.push_str(", ask every time");
                }
                if !rule.effective {
                    what.push_str("  (no effect: a workspace can't allow)");
                }
                out.push(
                    settings_frame::row(
                        rule.rule,
                        Some(what.into()),
                        div().when(removable, |el| {
                            el.child(
                                Button::new(SharedString::from(format!("remove-rule-{id}")))
                                    .xsmall()
                                    .outline()
                                    .label("Remove")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.remove_rule(id.clone(), window, cx)
                                    })),
                            )
                        }),
                    )
                    .into_any_element(),
                );
            }
        }
        out.push(subheading("Allowed for this session").into_any_element());
        out.push(
            note(
                "\"Allow for session\" lets that agent or MCP client do it again without asking, \
                 until the daemon restarts. For requests it covers one host and environment, and \
                 reads or writes only.",
            )
            .pt(px(0.))
            .pb(theme::SPACE_8)
            .into_any_element(),
        );
        if let Some(n) = load_note(&self.grants, "This backend has no approvals.") {
            out.push(n);
        }
        if let Some(grants) = self.grants.ready().cloned() {
            if grants.is_empty() {
                out.push(
                    settings_frame::row("Grants", None, settings_frame::value_text("none"))
                        .into_any_element(),
                );
            }
            for grant in grants {
                let id = grant.grant_id.clone();
                let what = match &grant.scope {
                    Some(scope) => format!("{}: {scope}", grant.action),
                    None => format!("{} (any input)", grant.action),
                };
                out.push(
                    settings_frame::row(
                        model::caller_label(&grant.caller),
                        Some(what.into()),
                        Button::new(SharedString::from(format!("revoke-{id}")))
                            .xsmall()
                            .outline()
                            .label("Revoke")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.revoke_grant(id.clone(), window, cx)
                            })),
                    )
                    .into_any_element(),
                );
            }
        }
        out
    }

    fn render_advanced(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let shown = crate::app::agent_shown(cx);
        vec![
            settings_frame::row(
                "Show built-in agent",
                Some(
                    "The agent panel (⌘I), its top-bar button and its settings. It needs a \
                     provider API key."
                        .into(),
                ),
                ui::Switch::new("show-agent")
                    .checked(shown)
                    .on_click(cx.listener(|this, checked: &bool, window, cx| {
                        this.set_show_agent(*checked, window, cx)
                    })),
            )
            .into_any_element(),
        ]
    }

    /// Settings → Advanced → "Show built-in agent": remembered in app.json
    /// and applied to every window through the `ShowAgent` global.
    pub(crate) fn set_show_agent(
        &mut self,
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.persist {
            crate::config::remember_show_agent(show);
        }
        cx.set_global(crate::app::ShowAgent(show));
        if !show && self.section == Section::Agent {
            self.show(Section::Advanced, window, cx);
        }
        cx.notify();
    }

    fn render_agent(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if let Some(n) = load_note(&self.credentials, "This backend has no built-in agent.") {
            out.push(n);
        }
        if let Some(creds) = self.credentials.ready().cloned() {
            for provider in creds.providers.clone() {
                let label = provider_label(&provider);
                let source = source_label(&provider);
                let location = serde_json::to_value(&provider.secret).unwrap_or(Value::Null);
                let keychain = provider.source == CredentialSourceName::Keychain;
                let set_provider = provider.clone();
                let name = provider.secret.name.clone();
                let title = if provider.configured {
                    format!("{label} (default)")
                } else {
                    label.to_owned()
                };
                out.push(
                    settings_frame::row(
                        title,
                        Some(source.into()),
                        ui::h_flex()
                            .gap(theme::SPACE_6)
                            .child(
                                Button::new(SharedString::from(format!("set-key-{name}")))
                                    .xsmall()
                                    .outline()
                                    .label(if keychain {
                                        "Replace key…"
                                    } else {
                                        "Set key…"
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.prompt_key(&set_provider, window, cx)
                                    })),
                            )
                            .when(keychain, |el| {
                                el.child(
                                    Button::new(SharedString::from(format!("remove-key-{name}")))
                                        .xsmall()
                                        .ghost()
                                        .label("Remove")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.remove_key(location.clone(), window, cx)
                                        })),
                                )
                            }),
                    )
                    .into_any_element(),
                );
            }
            out.push(
                settings_frame::row(
                    "Model",
                    Some("Saved on Enter or when the field loses focus.".into()),
                    ui::h_flex()
                        .gap(theme::SPACE_6)
                        .child(div().w(px(170.)).child(Input::new(&self.model).small()))
                        .child(
                            div()
                                .min_w(px(96.))
                                .child(Select::new(&self.effort).small()),
                        ),
                )
                .into_any_element(),
            );
        }
        out
    }
}

impl Focusable for Settings {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Settings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let section = self.section;
        let rows = match section {
            Section::General => self.render_general(cx),
            Section::Daemon => self.render_daemon(cx),
            Section::Browser => self.render_browser(cx),
            Section::Mcp => self.render_mcp(cx),
            Section::Approvals => self.render_approvals(cx),
            Section::Advanced => self.render_advanced(cx),
            Section::Agent => self.render_agent(cx),
        };
        let nav = self.render_nav(cx);
        let body = ui::v_flex()
            .w_full()
            .max_w(px(720.))
            .child(settings_frame::section_header(
                section.title(),
                Some(Self::description(section).into()),
            ))
            .children(rows);
        div()
            .id("settings")
            .key_context(SETTINGS_CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .font_family(theme::FONT_FAMILY)
            .child(settings_frame::frame(
                "Settings",
                div().children(nav),
                body,
                |window, _| window.remove_window(),
            ))
    }
}

#[cfg(test)]
mod tests;
