//! The main window, laid out as every Windlass app: the top bar (the
//! context pill, always shown, red on prod; the namespace pill; the search
//! field that opens the palette; the approvals pill), the kinds on the
//! left with their counts, a page (a resource list, the apply page, the
//! port forwards) with the selected object's inspector on the right
//! (overview, YAML, events, logs, exec), the status bar and the approval
//! cards docked bottom left. `CapstanApp` holds the
//! backend handle ([`Api`]) and listens to its events, so an approval an
//! agent raises in the daemon shows up here at once.
//!
//! Every read and change is a registry action: `context.list`,
//! `resource.*`, `log.read`, `pod.exec`, `workload.*`, `rollout.undo`,
//! `port.*`, `context.tag`, `approval.respond`, or any action from the
//! palette. The window never talks to a cluster itself.
//!
//! The rest of the window's behavior is in `app/`: the object's detail
//! (`detail.rs`), the changes it makes (`changes.rs`) and the drawing: the
//! shell and pickers (`render.rs`), the inspector (`inspector.rs`), the
//! apply and forwards pages (`pages.rs`).

mod changes;
mod detail;
mod inspector;
mod pages;
mod render;

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use capstan_core::{
    Event,
    actions::{ApplyOutput, ContextListOutput, ContextRow, LogOutput, RevealOutput, TableOutput},
    forward::ForwardInfo,
    pod_actions::{ExecOutput, PortListOutput},
};
use futures::StreamExt as _;
use gpui::{
    App, AppContext as _, Bounds, Context, Entity, FocusHandle, Focusable, QuitMode, SharedString,
    Task, TaskExt as _, Window, WindowBounds, WindowOptions, px, size,
};
use serde_json::{Value, json};
use windlass_core::action::{ActionError, ActionSpec, SideEffect};
use windlass_ui::{
    approvals::{ApprovalEvent, ApprovalStack},
    empty::{EmptyState, ErrorState, LoadingState},
    palette::{Palette, PaletteChosen, PaletteEntry, skeleton},
    table::{Column, Row, SortDir, TableEvent, TableState},
};

use crate::{
    actions::{
        self, FocusApprovals, OpenCommandPalette, OpenSettings, PickContext, PickNamespace, Quit,
        Refresh, ShowApply, ShowForwards, ShowResources, ToggleAutoRefresh,
    },
    api::{Api, Target},
    config::{self, AppConfig},
    model::{self, KINDS, Picked},
    palette::{self as commands, Command, InputContext, UiCommand},
    settings::{self as capstan_settings, SettingsEvent},
    ui::{self, EditorState, IconName, InputEvent, InputState, NoticeKind},
};

/// The namespace picker's first entry.
const ALL_NAMESPACES: &str = "All namespaces";

/// The most objects a list (and a count) reads.
const LIST_LIMIT: u32 = 2000;

/// How often a followed log is re-read.
const FOLLOW_EVERY: Duration = Duration::from_secs(2);

/// Starts the app and opens the main window. Returns when the app quits.
pub fn run() {
    let api = match crate::api::connect(&format!("app-{}", std::process::id())) {
        Ok(api) => api,
        Err(e) => {
            eprintln!("capstan: {e}");
            std::process::exit(1);
        }
    };
    let saved = config::read();
    gpui_platform::application()
        .with_assets(ui::assets())
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            init(cx);
            set_menus(cx);
            open_main_window(api, saved, cx);
        });
}

/// Registers the widget library, theme, keymap and app-level actions.
pub fn init(cx: &mut App) {
    ui::init(cx);
    actions::bind_keys(cx);
    cx.on_action(|_: &Quit, cx| cx.quit());
}

fn set_menus(cx: &mut App) {
    cx.set_menus([gpui::Menu {
        name: "Capstan".into(),
        items: vec![
            gpui::MenuItem::action("Settings…", OpenSettings),
            gpui::MenuItem::separator(),
            gpui::MenuItem::action("Quit Capstan", Quit),
        ],
        disabled: false,
    }]);
}

fn open_main_window(api: Api, saved: AppConfig, cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(960.), px(560.))),
        ..ui::integrated_window_options("Capstan")
    };
    cx.open_window(options, |window, cx| {
        let app = cx.new(|cx| CapstanApp::new(api, Some(saved), window, cx));
        let focus = app.read(cx).focus_handle.clone();
        focus.focus(window, cx);
        ui::root(app, window, cx)
    })
    .detach_and_log_err(cx);
}

/// What the main area shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Resources,
    Apply,
    Forwards,
}

/// The inspector's tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Overview,
    Yaml,
    Events,
    Logs,
    Exec,
}

impl Tab {
    pub fn label(self) -> &'static str {
        match self {
            Tab::Overview => "Overview",
            Tab::Yaml => "YAML",
            Tab::Events => "Events",
            Tab::Logs => "Logs",
            Tab::Exec => "Exec",
        }
    }

    /// The tabs an object of `kind` has.
    pub fn of(kind: &str) -> Vec<Tab> {
        let verbs = model::verbs(kind);
        let mut tabs = vec![Tab::Overview, Tab::Yaml, Tab::Events];
        if verbs.logs {
            tabs.push(Tab::Logs);
        }
        if verbs.exec {
            tabs.push(Tab::Exec);
        }
        tabs
    }
}

/// The selected object's detail, as the actions returned it.
#[derive(Debug, Default)]
pub struct Detail {
    /// Bumped on every new selection: answers for an older one are dropped.
    pub seq: u64,
    pub loading: bool,
    /// `resource.get` as YAML (Secret values masked).
    pub yaml: Option<String>,
    /// `resource.get` as JSON (containers, replicas, revision).
    pub object: Option<Value>,
    pub events: Option<TableOutput>,
    pub error: Option<String>,
    /// `resource.reveal`'s values, after the user confirmed; dropped with
    /// the selection.
    pub revealed: Option<RevealOutput>,
    /// The container logs and exec use (None: the pod's default).
    pub container: Option<String>,
    pub logs: Option<LogOutput>,
    pub logs_error: Option<String>,
    pub logs_loading: bool,
    pub exec: Option<ExecOutput>,
    pub exec_error: Option<String>,
    pub exec_running: bool,
    /// The pods a workload or Service runs on (`resource.list` with its
    /// selector).
    pub pods: Option<TableOutput>,
}

pub struct CapstanApp {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) api: Api,
    /// Remembers the context, namespace and kind (off in tests).
    remember: bool,
    pub(crate) list: Option<ContextListOutput>,
    pub(crate) list_error: Option<String>,
    /// The context every call names. Switching is explicit (the picker).
    pub(crate) context: Option<String>,
    pub(crate) namespaces: Vec<String>,
    /// None: every namespace.
    pub(crate) namespace: Option<String>,
    /// An index into [`KINDS`].
    pub(crate) kind: usize,
    pub(crate) table: Option<TableOutput>,
    pub(crate) table_error: Option<String>,
    pub(crate) table_loading: bool,
    /// The list drawn (the table's rows as the table view's).
    pub(crate) objects: Entity<TableState>,
    /// The headers the list's columns were made from.
    list_headers: Vec<String>,
    /// The list's filter field.
    pub(crate) filter: Entity<InputState>,
    /// Bumped on every table load: answers for an older one are dropped.
    table_seq: u64,
    /// When the list was last read.
    pub(crate) refreshed: Option<Instant>,
    /// Objects per kind in the context and namespace shown, as last read.
    pub(crate) counts: HashMap<&'static str, usize>,
    /// Warnings among the events, as last read.
    pub(crate) event_warnings: Option<usize>,
    /// Bumped when the context or namespace changes: older counts are
    /// dropped.
    counts_seq: u64,
    pub(crate) picked: Option<Picked>,
    pub(crate) detail: Detail,
    pub(crate) tab: Tab,
    pub(crate) view: View,
    tail: Entity<InputState>,
    since: Entity<InputState>,
    pub(crate) previous: bool,
    pub(crate) follow: bool,
    pub(crate) command: Entity<InputState>,
    pub(crate) manifest: Entity<EditorState>,
    /// The last dry run and the manifest it was for.
    pub(crate) dry_run: Option<(String, ApplyOutput)>,
    pub(crate) dry_run_error: Option<String>,
    pub(crate) applying: bool,
    pub(crate) forwards: Vec<ForwardInfo>,
    /// The forwards page's list.
    pub(crate) forwards_list: Entity<TableState>,
    /// The forward shown in the inspector (its id).
    pub(crate) forward_picked: Option<String>,
    pub(crate) approvals: Entity<ApprovalStack>,
    specs: Option<Vec<ActionSpec>>,
    /// Seconds between table refreshes; None: off.
    pub(crate) auto_refresh: Option<u64>,
    refresh_secs: u64,
    last_refresh: Instant,
    last_follow: Instant,
    ticker: Option<Task<()>>,
    /// Every notification shown, for tests.
    pub(crate) notices: Vec<String>,
    tasks: Vec<Task<()>>,
    _events: Task<()>,
}

impl CapstanApp {
    /// The window's view. `saved` is the app config (None in tests: nothing
    /// is read or remembered, no auto-refresh).
    pub fn new(
        api: Api,
        saved: Option<AppConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let remember = saved.is_some();
        let saved = saved.unwrap_or_default();
        let objects = cx.new(|_| TableState::new("resource-list", Vec::new()));
        cx.subscribe(&objects, |this, _, event: &TableEvent, cx| {
            let TableEvent::Select { index, .. } = event;
            this.pick_row(*index, cx);
        })
        .detach();
        let filter = ui::text_input("Filter by name, status, image…", "", window, cx);
        cx.subscribe(&filter, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let query = input.read(cx).value().to_string();
                this.objects.update(cx, |t, cx| t.set_filter(query, cx));
            }
        })
        .detach();
        let forwards_list = cx.new(|_| {
            TableState::new("forward-list", forward_columns()).empty_state(
                EmptyState::new("No port forwards running.")
                    .icon(IconName::ExternalLink)
                    .detail(
                        "Start one from a pod, a Service or a workload (Port forward…): it runs \
                         in the daemon until stopped, its pod goes away, or 30 minutes without \
                         a connection.",
                    )
                    .action("Show pods", |window, cx| {
                        window.dispatch_action(Box::new(ShowResources), cx);
                    }),
            )
        });
        cx.subscribe(&forwards_list, |this, _, event: &TableEvent, cx| {
            let TableEvent::Select { id, .. } = event;
            this.forward_picked = Some(id.to_string());
            cx.notify();
        })
        .detach();
        let approvals = cx.new(|_| crate::approvals::stack(api.clone()));
        cx.subscribe_in(
            &approvals,
            window,
            |this, _, event: &ApprovalEvent, window, cx| match event {
                ApprovalEvent::Error(message) => {
                    this.notify(NoticeKind::Error, message.clone(), window, cx);
                }
                // An approved change may have changed what the table shows.
                ApprovalEvent::Removed(_) => {
                    this.load_table(cx);
                    this.load_forwards(cx);
                }
                ApprovalEvent::Added(_) => cx.notify(),
            },
        )
        .detach();
        // Approvals raised before this window opened.
        approvals.update(cx, |a, cx| a.resync(window, cx));
        let kind = saved
            .kind
            .as_deref()
            .and_then(|k| KINDS.iter().position(|kind| kind.kind == k))
            .unwrap_or(0);
        let refresh_secs = saved.refresh_secs();
        let command = ui::text_input("ls -la /   (no shell: sh -c '…' for pipes)", "", window, cx);
        cx.subscribe_in(
            &command,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.run_exec(window, cx);
                }
            },
        )
        .detach();
        let events = Self::listen(api.clone(), window, cx);
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            remember,
            list: None,
            list_error: None,
            context: saved.context.clone(),
            namespaces: Vec::new(),
            namespace: model::chosen_namespace(saved.namespace.clone()),
            kind,
            table: None,
            table_error: None,
            table_loading: false,
            objects,
            list_headers: Vec::new(),
            filter,
            table_seq: 0,
            refreshed: None,
            counts: HashMap::new(),
            event_warnings: None,
            counts_seq: 0,
            picked: None,
            detail: Detail::default(),
            tab: Tab::Overview,
            view: View::Resources,
            tail: ui::text_input("200", "200", window, cx),
            since: ui::text_input("10m, 1h", "", window, cx),
            previous: false,
            follow: false,
            command,
            manifest: ui::plain_editor(window, cx),
            dry_run: None,
            dry_run_error: None,
            applying: false,
            forwards: Vec::new(),
            forwards_list,
            forward_picked: None,
            approvals,
            specs: None,
            auto_refresh: (remember && saved.auto_refresh != Some(false)).then_some(refresh_secs),
            refresh_secs,
            last_refresh: Instant::now(),
            last_follow: Instant::now(),
            ticker: None,
            notices: Vec::new(),
            tasks: Vec::new(),
            _events: events,
            api,
        };
        this.load_specs(cx);
        this.load_contexts(cx);
        this.load_forwards(cx);
        // The ticker also keeps "refreshed 3s ago" current (not in tests).
        if remember {
            this.ensure_ticker(window, cx);
        }
        this
    }

    pub(crate) fn refresh_secs(&self) -> u64 {
        self.refresh_secs
    }

    fn load_specs(&mut self, cx: &mut Context<Self>) {
        let specs = self.api.specs();
        let task = cx.spawn(async move |this, cx| {
            if let Ok(specs) = specs.await {
                this.update(cx, |this, cx| {
                    let titles = specs
                        .iter()
                        .map(|s| (s.id.to_string(), s.title.clone()))
                        .collect();
                    this.approvals
                        .update(cx, |a, cx| a.set_action_titles(titles, cx));
                    this.specs = Some(specs);
                })
                .ok();
            }
        });
        self.push(task);
    }

    /// Forwards backend events until the window closes or the backend goes
    /// away.
    fn listen(api: Api, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            let mut stream = match api.subscribe().await {
                Ok(stream) => stream,
                Err(e) => {
                    eprintln!("capstan: cannot subscribe to events: {}", e.message);
                    return;
                }
            };
            while let Some(item) = stream.next().await {
                let alive = this.update_in(cx, |this, window, cx| match item {
                    Ok(event) => this.on_backend_event(&event, window, cx),
                    // Events were dropped: re-read what they would have said.
                    Err(_) => this.approvals.update(cx, |a, cx| a.resync(window, cx)),
                });
                if alive.is_err() {
                    return;
                }
            }
            this.update_in(cx, |this, window, cx| {
                this.notify(
                    NoticeKind::Warning,
                    "The daemon went away: reconnect in Settings (⌘,)",
                    window,
                    cx,
                );
            })
            .ok();
        })
    }

    fn on_backend_event(&mut self, event: &Event, window: &mut Window, cx: &mut Context<Self>) {
        self.approvals
            .update(cx, |a, cx| a.on_event(event, window, cx));
    }

    pub(crate) fn notify(
        &mut self,
        kind: NoticeKind,
        message: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let message = message.into();
        self.notices.push(message.to_string());
        ui::notify(window, kind, message, cx);
    }

    pub(crate) fn push(&mut self, task: Task<()>) {
        self.tasks.retain(|t| !t.is_ready());
        self.tasks.push(task);
    }

    fn remember(&self) {
        if !self.remember {
            return;
        }
        config::write(&AppConfig {
            context: self.context.clone(),
            namespace: self.namespace.clone(),
            kind: Some(self.kind().kind.to_owned()),
            refresh_secs: Some(self.refresh_secs),
            auto_refresh: Some(self.auto_refresh.is_some()),
        });
    }

    // ---- Contexts and namespaces ------------------------------------------

    /// The context shown, as `context.list` described it.
    pub(crate) fn context_row(&self) -> Option<&ContextRow> {
        let name = self.context.as_deref()?;
        self.list.as_ref()?.contexts.iter().find(|c| c.name == name)
    }

    /// Re-reads the contexts. The first time, picks one: the one shown last
    /// (if it still exists), else the kubeconfig's current, else the first.
    pub(crate) fn load_contexts(&mut self, cx: &mut Context<Self>) {
        let call = self
            .api
            .call::<ContextListOutput>("context.list", json!({}));
        let task = cx.spawn(async move |this, cx| {
            let result = call.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(list) => {
                        let known = |name: &str| list.contexts.iter().any(|c| c.name == name);
                        let first_time = this.list.is_none();
                        let chosen = this
                            .context
                            .clone()
                            .filter(|c| known(c))
                            .or_else(|| list.current.clone().filter(|c| known(c)))
                            .or_else(|| list.contexts.first().map(|c| c.name.clone()));
                        let changed = chosen != this.context;
                        this.list = Some(list);
                        this.list_error = None;
                        if changed {
                            this.context = chosen;
                            if this.namespace.is_some() || first_time {
                                this.namespace = Some(this.default_namespace());
                            }
                        }
                        if first_time || changed {
                            this.load_namespaces(cx);
                            this.load_table(cx);
                            this.load_counts(cx);
                        }
                    }
                    Err(e) => this.list_error = Some(error_text(&e)),
                }
                cx.notify();
            })
            .ok();
        });
        self.push(task);
    }

    /// The context's namespace, else `default`.
    pub(crate) fn default_namespace(&self) -> String {
        self.context_row()
            .and_then(|c| c.namespace.clone())
            .unwrap_or_else(|| "default".to_owned())
    }

    /// Shows `context`: its default namespace, the same kind, nothing
    /// selected.
    pub(crate) fn switch_context(
        &mut self,
        context: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.context.as_deref() == Some(context.as_str()) {
            return;
        }
        self.context = Some(context.clone());
        self.namespace = Some(self.default_namespace());
        self.namespaces.clear();
        self.clear_selection(cx);
        self.dry_run = None;
        self.remember();
        self.load_namespaces(cx);
        self.load_table(cx);
        self.load_counts(cx);
        let prod = self.context_row().is_some_and(|c| c.prod);
        self.notify(
            if prod {
                NoticeKind::Warning
            } else {
                NoticeKind::Info
            },
            if prod {
                format!("Now on {context} (prod)")
            } else {
                format!("Now on {context}")
            },
            window,
            cx,
        );
    }

    fn load_namespaces(&mut self, cx: &mut Context<Self>) {
        let Some(context) = self.context.clone() else {
            return;
        };
        let call = self.api.call::<TableOutput>(
            "resource.list",
            json!({ "context": context, "kind": "namespaces", "limit": LIST_LIMIT }),
        );
        let task = cx.spawn(async move |this, cx| {
            let Ok(table) = call.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if this.context.as_deref() != Some(table.context.as_str()) {
                    return;
                }
                let name = table.columns.iter().position(|c| c == "NAME").unwrap_or(0);
                this.namespaces = table
                    .rows
                    .iter()
                    .filter_map(|r| r.get(name).cloned())
                    .collect();
                cx.notify();
            })
            .ok();
        });
        self.push(task);
    }

    /// Opens the namespace picker: every namespace and "All namespaces",
    /// filtered as typed.
    pub(crate) fn pick_namespace(
        &mut self,
        _: &PickNamespace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_namespaces(cx);
        let shown = |ns: Option<&str>| {
            if ns == self.namespace.as_deref() {
                "shown".to_owned()
            } else {
                String::new()
            }
        };
        let mut entries = vec![PaletteEntry {
            title: ALL_NAMESPACES.to_owned(),
            detail: shown(None),
            effect: "ui",
            group: "Namespaces".to_owned(),
            shortcut: None,
            command: None::<String>,
        }];
        let mut names = self.namespaces.clone();
        if let Some(ns) = &self.namespace
            && !names.contains(ns)
        {
            names.push(ns.clone());
        }
        entries.extend(names.into_iter().map(|ns| PaletteEntry {
            title: ns.clone(),
            detail: shown(Some(&ns)),
            effect: "ui",
            group: "Namespaces".to_owned(),
            shortcut: None,
            command: Some(ns),
        }));
        let palette = cx.new(|cx| Palette::new(entries, window, cx));
        cx.subscribe_in(
            &palette,
            window,
            |this, _, PaletteChosen(entry), window, cx| {
                ui::close_dialog(window, cx);
                if entry.command != this.namespace {
                    this.set_namespace(entry.command.clone(), window, cx);
                }
            },
        )
        .detach();
        let focus = palette.read(cx).state().read(cx).focus_handle(cx);
        ui::open_view_dialog(palette.into(), focus, window, cx);
    }

    pub(crate) fn set_namespace(
        &mut self,
        namespace: Option<String>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.namespace = model::chosen_namespace(namespace);
        self.clear_selection(cx);
        self.remember();
        self.load_table(cx);
        self.load_counts(cx);
        cx.notify();
    }

    // ---- The table --------------------------------------------------------

    pub(crate) fn kind(&self) -> &'static model::Kind {
        KINDS.get(self.kind).unwrap_or(&KINDS[0])
    }

    pub(crate) fn set_kind(&mut self, kind: usize, cx: &mut Context<Self>) {
        if kind >= KINDS.len() {
            return;
        }
        self.view = View::Resources;
        if kind != self.kind {
            self.kind = kind;
            self.table = None;
            self.clear_selection(cx);
            self.remember();
        }
        self.load_table(cx);
        cx.notify();
    }

    /// `resource.list`'s input for `kind` in the context and namespace
    /// shown.
    fn list_input(&self, kind: &model::Kind) -> Option<Value> {
        let context = self.context.clone()?;
        let mut input = json!({ "context": context, "kind": kind.arg, "limit": LIST_LIMIT });
        match &self.namespace {
            Some(ns) if kind.namespaced => input["namespace"] = json!(ns),
            Some(_) => {}
            None => input["all_namespaces"] = json!(true),
        }
        Some(input)
    }

    /// Re-reads the table (`resource.list`).
    pub(crate) fn load_table(&mut self, cx: &mut Context<Self>) {
        let kind = self.kind();
        let Some(input) = self.list_input(kind) else {
            return;
        };
        self.table_seq += 1;
        let seq = self.table_seq;
        self.table_loading = true;
        self.last_refresh = Instant::now();
        if self.table.as_ref().is_none_or(|t| t.kind != kind.kind) {
            self.objects.update(cx, |t, cx| {
                t.set_loading(
                    LoadingState::new().caption(format!("Listing {}", kind.label)),
                    cx,
                );
            });
        }
        let call = self.api.call::<TableOutput>("resource.list", input);
        let task = cx.spawn(async move |this, cx| {
            let result = call.await;
            this.update(cx, |this, cx| {
                if seq != this.table_seq {
                    return;
                }
                this.table_loading = false;
                match result {
                    Ok(table) => {
                        this.show_table(&table, cx);
                        this.counts.insert(kind.kind, table.rows.len());
                        if kind.kind == "Event" {
                            this.event_warnings = Some(model::warnings(&table));
                        }
                        this.refreshed = Some(Instant::now());
                        this.table = Some(table);
                        this.table_error = None;
                        this.reselect(cx);
                    }
                    Err(e) => {
                        let message = error_text(&e);
                        let owner = cx.weak_entity();
                        this.objects.update(cx, |t, cx| {
                            t.set_error(
                                ErrorState::new(message.clone())
                                    .title(format!("Couldn't list {}", kind.label.to_lowercase()))
                                    .on_retry(move |_, cx| {
                                        owner.update(cx, |this, cx| this.load_table(cx)).ok();
                                    }),
                                cx,
                            );
                        });
                        this.table_error = Some(message);
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.push(task);
    }

    /// Puts `table` in the list: new columns when its headers changed
    /// (another kind, or every namespace), events newest first.
    fn show_table(&mut self, table: &TableOutput, cx: &mut Context<Self>) {
        let kind = self.kind();
        let rows = model::rows_of(table, kind);
        let empty = self.empty_state(kind);
        if table.columns == self.list_headers {
            self.objects.update(cx, |t, cx| {
                t.set_empty_state(empty, cx);
                t.set_rows(rows, cx);
            });
            return;
        }
        self.list_headers = table.columns.clone();
        let columns = model::columns_of(table);
        let age = columns.iter().position(|c| c.title() == "Age");
        let events = table.kind == "Event";
        self.objects.update(cx, |t, cx| {
            t.set_empty_state(empty, cx);
            t.set_columns(columns, rows, cx);
            if events && let Some(age) = age {
                t.set_sort(Some((age, SortDir::Asc)), cx);
            }
        });
    }

    /// What an empty list of `kind` says, and the one action that fills it.
    fn empty_state(&self, kind: &model::Kind) -> EmptyState {
        let place = match (&self.namespace, kind.namespaced) {
            (Some(ns), true) => format!(" in {ns}"),
            _ => String::new(),
        };
        let empty = EmptyState::new(format!("No {}{place}.", kind.label.to_lowercase()))
            .icon(render::kind_icon(kind.kind));
        match kind.kind {
            "Event" => empty.detail("Events expire after an hour."),
            "Node" => empty,
            _ => empty.action("Apply a manifest", |window, cx| {
                window.dispatch_action(Box::new(ShowApply), cx);
            }),
        }
    }

    /// Counts every other kind in the context and namespace shown (one
    /// `resource.list` each), for the nav.
    pub(crate) fn load_counts(&mut self, cx: &mut Context<Self>) {
        self.counts_seq += 1;
        self.counts.clear();
        self.event_warnings = None;
        let seq = self.counts_seq;
        let current = self.kind().kind;
        for kind in KINDS.iter().filter(|k| k.kind != current) {
            let Some(input) = self.list_input(kind) else {
                return;
            };
            let call = self.api.call::<TableOutput>("resource.list", input);
            let task = cx.spawn(async move |this, cx| {
                let Ok(table) = call.await else {
                    return;
                };
                this.update(cx, |this, cx| {
                    if seq != this.counts_seq {
                        return;
                    }
                    this.counts.insert(kind.kind, table.rows.len());
                    if kind.kind == "Event" {
                        this.event_warnings = Some(model::warnings(&table));
                    }
                    cx.notify();
                })
                .ok();
            });
            self.push(task);
        }
    }

    /// After a reload, selects the picked object's row again, or drops the
    /// selection if it is gone.
    fn reselect(&mut self, cx: &mut Context<Self>) {
        let Some(picked) = self.picked.clone() else {
            return;
        };
        let id = model::row_id(&picked);
        let there = self.objects.read(cx).rows().iter().any(|r| r.id == id);
        if there {
            self.objects.update(cx, |t, cx| t.select(Some(id), cx));
        } else {
            self.clear_selection(cx);
        }
    }

    /// Shows the object on `row` of the table.
    pub(crate) fn pick_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(table) = &self.table else {
            return;
        };
        let picked = model::picked(table, self.kind(), row);
        let Some(picked) = picked.filter(|p| Some(p) != self.picked.as_ref()) else {
            return;
        };
        let id = model::row_id(&picked);
        self.objects.update(cx, |t, cx| t.select(Some(id), cx));
        self.picked = Some(picked);
        if !Tab::of(self.kind().kind).contains(&self.tab) {
            self.tab = Tab::Overview;
        }
        self.load_detail(true, cx);
        cx.notify();
    }

    /// Escape: closes the inspector shown (the picked object or forward).
    pub(crate) fn close_inspector(&mut self, cx: &mut Context<Self>) {
        match self.view {
            View::Resources if self.picked.is_some() => self.clear_selection(cx),
            View::Forwards if self.forward_picked.is_some() => {
                self.forward_picked = None;
                self.forwards_list.update(cx, |t, cx| t.select(None, cx));
                cx.notify();
            }
            _ => cx.propagate(),
        }
    }

    /// Closes the inspector.
    pub(crate) fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.picked = None;
        self.detail = Detail {
            seq: self.detail.seq + 1,
            ..Detail::default()
        };
        self.follow = false;
        self.objects.update(cx, |t, cx| t.select(None, cx));
        cx.notify();
    }

    // ---- Refreshing -------------------------------------------------------

    pub(crate) fn refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        self.load_contexts(cx);
        self.load_forwards(cx);
        match self.view {
            View::Resources => {
                self.load_table(cx);
                self.load_counts(cx);
                if self.picked.is_some() {
                    self.load_detail(false, cx);
                }
            }
            View::Forwards | View::Apply => {}
        }
    }

    pub(crate) fn toggle_auto_refresh(
        &mut self,
        _: &ToggleAutoRefresh,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.auto_refresh = match self.auto_refresh {
            Some(_) => None,
            None => Some(self.refresh_secs),
        };
        if self.auto_refresh.is_some() {
            self.ensure_ticker(window, cx);
        }
        self.remember();
        cx.notify();
    }

    pub(crate) fn set_follow(&mut self, follow: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.follow = follow;
        if follow {
            self.ensure_ticker(window, cx);
            self.load_logs(cx);
        }
        cx.notify();
    }

    /// Starts the once-a-second tick that drives auto-refresh and log
    /// following.
    fn ensure_ticker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ticker.is_some() {
            return;
        }
        self.ticker = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update_in(cx, |this, window, cx| this.tick(window, cx));
                if alive.is_err() {
                    return;
                }
            }
        }));
    }

    /// Refreshes the table when it is due and in sight (the window drawn,
    /// the browser shown, nothing in flight); re-reads a followed log.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_visible() || self.view != View::Resources {
            return;
        }
        // "refreshed Ns ago".
        cx.notify();
        if let Some(secs) = self.auto_refresh
            && !self.table_loading
            && self.last_refresh.elapsed() >= Duration::from_secs(secs)
        {
            self.load_table(cx);
        }
        if self.follow
            && self.tab == Tab::Logs
            && !self.detail.logs_loading
            && self.last_follow.elapsed() >= FOLLOW_EVERY
        {
            self.load_logs(cx);
        }
    }

    // ---- Port forwards ----------------------------------------------------

    pub(crate) fn load_forwards(&mut self, cx: &mut Context<Self>) {
        let call = self.api.call::<PortListOutput>("port.list", json!({}));
        let task = cx.spawn(async move |this, cx| {
            if let Ok(out) = call.await {
                this.update(cx, |this, cx| {
                    this.forwards = out.forwards;
                    let rows = this.forwards.iter().map(forward_row).collect();
                    this.forwards_list.update(cx, |t, cx| t.set_rows(rows, cx));
                    if let Some(id) = &this.forward_picked
                        && !this.forwards.iter().any(|f| &f.id == id)
                    {
                        this.forward_picked = None;
                    }
                    cx.notify();
                })
                .ok();
            }
        });
        self.push(task);
    }

    // ---- Palette, settings and the rest -----------------------------------

    fn open_command_palette(
        &mut self,
        _: &OpenCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries = commands::entries(self.specs.as_deref().unwrap_or_default(), window);
        let palette = cx.new(|cx| Palette::new(entries, window, cx));
        cx.subscribe_in(
            &palette,
            window,
            |this, _, PaletteChosen(entry), window, cx| {
                ui::close_dialog(window, cx);
                match &entry.command {
                    Command::Ui(command) => this.ui_command(*command, window, cx),
                    Command::Action(id) => this.invoke_from_context(id, window, cx),
                }
            },
        )
        .detach();
        let focus = palette.read(cx).state().read(cx).focus_handle(cx);
        ui::open_view_dialog(palette.into(), focus, window, cx);
    }

    fn ui_command(&mut self, command: UiCommand, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            UiCommand::PickContext => self.pick_context(&PickContext, window, cx),
            UiCommand::PickNamespace => self.pick_namespace(&PickNamespace, window, cx),
            UiCommand::Refresh => self.refresh(&Refresh, window, cx),
            UiCommand::ToggleAutoRefresh => {
                self.toggle_auto_refresh(&ToggleAutoRefresh, window, cx);
            }
            UiCommand::Apply => self.show(View::Apply, cx),
            UiCommand::Forwards => self.show(View::Forwards, cx),
            UiCommand::Kind(ix) => self.set_kind(ix, cx),
            UiCommand::FocusApprovals => self.focus_approvals(&FocusApprovals, window, cx),
            UiCommand::Settings => self.open_settings(&OpenSettings, window, cx),
        }
    }

    pub(crate) fn show(&mut self, view: View, cx: &mut Context<Self>) {
        self.view = view;
        if view == View::Forwards {
            self.load_forwards(cx);
        }
        cx.notify();
    }

    /// Runs a registry action from the palette. Its input starts with what
    /// the window knows (context, namespace, the selected object); a read
    /// with everything it needs runs at once, anything else opens the
    /// input first.
    fn invoke_from_context(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(spec) = self
            .specs
            .as_ref()
            .and_then(|specs| specs.iter().find(|s| s.id.as_str() == id))
            .cloned()
        else {
            return;
        };
        let context = InputContext {
            context: self.context.as_deref(),
            namespace: self.namespace.as_deref(),
            picked: self.picked.as_ref(),
        };
        let inferred = commands::infer(id, &spec.input_schema, &context);
        if inferred.missing.is_empty() && spec.side_effect == SideEffect::Read {
            self.invoke(id.to_owned(), Value::Object(inferred.input), window, cx);
            return;
        }
        let start = skeleton(&spec.input_schema, &inferred);
        let text = serde_json::to_string_pretty(&start).unwrap_or_else(|_| start.to_string());
        let editor = ui::json_editor(text, window, cx);
        let owner = cx.weak_entity();
        let action = id.to_owned();
        ui::open_json_dialog(
            spec.title.clone().into(),
            format!("{} ({})", spec.description, spec.id).into(),
            editor,
            std::rc::Rc::new(move |text, window, cx| {
                let action = action.clone();
                owner
                    .update(cx, |this, cx| match serde_json::from_str::<Value>(&text) {
                        Ok(input) => this.invoke(action, input, window, cx),
                        Err(e) => {
                            this.notify(NoticeKind::Error, format!("Invalid JSON: {e}"), window, cx)
                        }
                    })
                    .ok();
            }),
            window,
            cx,
        );
    }

    /// Runs `id` with `input` as this window; the answer goes to a notice
    /// and the table, forwards and contexts are re-read after a change.
    fn invoke(&mut self, id: String, input: Value, window: &mut Window, cx: &mut Context<Self>) {
        let call = self.api.invoke(&id, input);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(output) => {
                    if id.starts_with("context.") {
                        this.load_contexts(cx);
                    }
                    if id.starts_with("port.") {
                        this.load_forwards(cx);
                    }
                    this.load_table(cx);
                    let message = format!("{id}: {}", summarize(&output));
                    this.notify(NoticeKind::Success, message, window, cx);
                }
                Err(e) => {
                    let message = format!("{id}: {}", error_text(&e));
                    this.notify(NoticeKind::Error, message, window, cx);
                }
            })
            .ok();
        });
        self.push(task);
    }

    fn open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        let frame = capstan_settings::frame(self, cx);
        cx.subscribe_in(
            &frame,
            window,
            |this, _, event: &SettingsEvent, window, cx| {
                let SettingsEvent::Reconnect(target) = event;
                this.reconnect(target.clone(), window, cx);
            },
        )
        .detach();
        windlass_ui::settings::open_dialog(frame, window, cx);
    }

    /// Moves every call to `target`, then re-reads what the new backend
    /// knows (approvals, contexts, the table, forwards, the specs).
    pub(crate) fn reconnect(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let swap = self.api.reconnect(target);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = swap.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(()) => {
                    this._events = Self::listen(this.api.clone(), window, cx);
                    this.approvals.update(cx, |a, cx| a.resync(window, cx));
                    this.load_specs(cx);
                    this.load_contexts(cx);
                    this.load_table(cx);
                    this.load_forwards(cx);
                    let message = format!("Actions now run {}", this.api.note());
                    this.notify(NoticeKind::Success, message, window, cx);
                    cx.notify();
                }
                Err(e) => this.notify(NoticeKind::Error, e, window, cx),
            })
            .ok();
        });
        self.push(task);
    }

    fn focus_approvals(&mut self, _: &FocusApprovals, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(focus) = self.approvals.read(cx).first_focus() {
            focus.focus(window, cx);
        }
    }

    fn show_resources(&mut self, _: &ShowResources, _: &mut Window, cx: &mut Context<Self>) {
        self.show(View::Resources, cx);
    }

    fn show_apply(&mut self, _: &ShowApply, _: &mut Window, cx: &mut Context<Self>) {
        self.show(View::Apply, cx);
    }

    fn show_forwards(&mut self, _: &ShowForwards, _: &mut Window, cx: &mut Context<Self>) {
        self.show(View::Forwards, cx);
    }
}

/// The forwards list's columns.
fn forward_columns() -> Vec<Column> {
    vec![
        Column::new("Address").mono().min_width(px(200.)),
        Column::new("Target").mono(),
        Column::new("Context").mono().flex().min_width(px(200.)),
        Column::new("Opened by"),
        Column::new("Connections").numeric(),
    ]
}

/// A forward as a row of the forwards list: its address (the URL for
/// HTTP), what it reaches, where (PROD marked), who opened it, its
/// connections.
fn forward_row(f: &ForwardInfo) -> Row {
    use windlass_ui::{chip::Tone, table::Cell};
    let place = format!("{} / {}", f.context, f.namespace);
    let tone = match (&f.last_error, f.active) {
        (Some(_), _) => Tone::Danger,
        (None, 0) => Tone::Neutral,
        (None, _) => Tone::Success,
    };
    Row {
        id: f.id.clone().into(),
        cells: vec![
            Cell::new(f.shown().to_owned()).dot(tone).strong(),
            Cell::new(format!("{} :{}", f.target, f.port)),
            if f.prod {
                Cell::new(format!("{place} · PROD")).dot(Tone::Danger)
            } else {
                Cell::new(place)
            },
            Cell::new(f.started_by.clone()),
            Cell::new(format!("{} · {} open", f.connections, f.active))
                .sort_key(f.connections as f64),
        ],
    }
}

/// An action error for the user: the message, and the code when it says
/// more (`approval_required`, `denied`, ...).
pub fn error_text(error: &ActionError) -> String {
    use windlass_core::action::ErrorCode;
    match error.code {
        ErrorCode::Internal | ErrorCode::InvalidInput | ErrorCode::NotFound => {
            error.message.clone()
        }
        code => format!("{code}: {}", error.message),
    }
}

/// A short, single-line rendering of an action output.
fn summarize(output: &Value) -> String {
    const MAX: usize = 160;
    let text = output.to_string();
    if text.chars().count() > MAX {
        let cut: String = text.chars().take(MAX).collect();
        format!("{cut}…")
    } else {
        text
    }
}

impl Focusable for CapstanApp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
mod tests;
