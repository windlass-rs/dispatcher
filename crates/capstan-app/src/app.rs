//! The main window: the header (the context, always shown, and the
//! namespace), the kinds on the left, the resource table over the selected
//! object's detail (YAML, events, logs, exec), the apply panel, the port
//! forwards, the status bar and the approval cards. `CapstanApp` holds the
//! backend handle ([`Api`]) and listens to its events, so an approval an
//! agent raises in the daemon shows up here at once.
//!
//! Every read and change is a registry action: `context.list`,
//! `resource.*`, `log.read`, `pod.exec`, `workload.*`, `rollout.undo`,
//! `port.*`, `context.tag`, `approval.respond`, or any action from the
//! palette. The window never talks to a cluster itself.
//!
//! The rest of the window's behavior is in `app/`: the object's detail
//! (`detail.rs`), the changes it makes (`changes.rs`) and the drawing
//! (`render.rs`).

mod changes;
mod detail;
mod render;

use std::time::{Duration, Instant};

use capstan_core::{
    Event,
    actions::{ApplyOutput, ContextListOutput, ContextRow, LogOutput, RevealOutput, TableOutput},
    forward::ForwardInfo,
    pod_actions::{ExecOutput, PortListOutput},
};
use futures::StreamExt as _;
use gpui::{
    App, AppContext as _, Bounds, Context, Entity, FocusHandle, Focusable, QuitMode, SharedString,
    Task, TaskExt as _, TitlebarOptions, Window, WindowBounds, WindowOptions, px, size,
};
use serde_json::{Value, json};
use windlass_core::action::{ActionError, ActionSpec, SideEffect};
use windlass_ui::{
    approvals::{ApprovalEvent, ApprovalStack},
    grid::{GridData, GridSelection},
    palette::{Palette, PaletteChosen, skeleton},
};

use crate::{
    actions::{
        self, FocusApprovals, OpenCommandPalette, OpenSettings, PickContext, Quit, Refresh,
        ShowApply, ShowForwards, ShowResources, ToggleAutoRefresh,
    },
    api::{Api, Target},
    config::{self, AppConfig},
    model::{self, KINDS, Picked},
    palette::{self as commands, Command, InputContext, UiCommand},
    settings::{CapstanSettings, CapstanSettingsEvent, SettingsEvent},
    ui::{
        self, EditorState, InputEvent, InputState, NoticeKind, SelectEvent, SelectState,
        grid::GridState,
    },
};

/// The namespace select's first item.
const ALL_NAMESPACES: &str = "All namespaces";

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
    let bounds = Bounds::centered(None, size(px(1320.), px(840.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(760.), px(480.))),
        titlebar: Some(TitlebarOptions {
            title: Some("Capstan".into()),
            ..Default::default()
        }),
        ..Default::default()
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

/// The detail's tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Yaml,
    Events,
    Logs,
    Exec,
}

impl Tab {
    pub fn label(self) -> &'static str {
        match self {
            Tab::Yaml => "YAML",
            Tab::Events => "Events",
            Tab::Logs => "Logs",
            Tab::Exec => "Exec",
        }
    }

    /// The tabs an object of `kind` has.
    pub fn of(kind: &str) -> Vec<Tab> {
        let verbs = model::verbs(kind);
        let mut tabs = vec![Tab::Yaml, Tab::Events];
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
    ns_select: Entity<SelectState<Vec<SharedString>>>,
    /// The select's items, as last set.
    ns_items: Vec<SharedString>,
    /// An index into [`KINDS`].
    pub(crate) kind: usize,
    pub(crate) table: Option<TableOutput>,
    pub(crate) table_error: Option<String>,
    pub(crate) table_loading: bool,
    pub(crate) grid: Entity<GridState>,
    /// Bumped on every table load: answers for an older one are dropped.
    table_seq: u64,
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
        let grid = ui::grid::grid_state(GridData::default(), window, cx);
        cx.observe(&grid, |this, _, cx| this.on_grid_changed(cx))
            .detach();
        let ns_select = ui::string_select(vec![ALL_NAMESPACES.into()], None, window, cx);
        cx.subscribe_in(
            &ns_select,
            window,
            |this, _, event: &SelectEvent<Vec<SharedString>>, window, cx| {
                let SelectEvent::Confirm(Some(value)) = event else {
                    return;
                };
                let namespace = (value.as_ref() != ALL_NAMESPACES).then(|| value.to_string());
                if namespace != this.namespace {
                    this.set_namespace(namespace, window, cx);
                }
            },
        )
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
            namespace: saved.namespace.clone(),
            ns_select,
            ns_items: vec![ALL_NAMESPACES.into()],
            kind,
            table: None,
            table_error: None,
            table_loading: false,
            grid,
            table_seq: 0,
            picked: None,
            detail: Detail::default(),
            tab: Tab::Yaml,
            view: View::Resources,
            tail: ui::text_input("200", "200", window, cx),
            since: ui::text_input("since: 10m, 1h", "", window, cx),
            previous: false,
            follow: false,
            command,
            manifest: ui::plain_editor(window, cx),
            dry_run: None,
            dry_run_error: None,
            applying: false,
            forwards: Vec::new(),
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
        if this.auto_refresh.is_some() {
            this.ensure_ticker(window, cx);
        }
        this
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
    fn default_namespace(&self) -> String {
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
            json!({ "context": context, "kind": "namespaces", "limit": 2000 }),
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

    /// The namespace select's items and selection, from `namespaces` and
    /// `namespace` (on render: setting them needs the window).
    fn sync_namespace_select(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut items: Vec<SharedString> = vec![ALL_NAMESPACES.into()];
        items.extend(
            self.namespaces
                .iter()
                .map(|n| SharedString::from(n.clone())),
        );
        if let Some(ns) = &self.namespace
            && !self.namespaces.contains(ns)
        {
            items.push(ns.clone().into());
        }
        let selected: SharedString = self
            .namespace
            .clone()
            .unwrap_or_else(|| ALL_NAMESPACES.to_owned())
            .into();
        let new_items = items != self.ns_items;
        if new_items {
            self.ns_items = items.clone();
        }
        self.ns_select.update(cx, |s, cx| {
            if new_items {
                s.set_items(items, window, cx);
            }
            if s.selected_value() != Some(&selected) {
                s.set_selected_value(&selected, window, cx);
            }
        });
    }

    pub(crate) fn set_namespace(
        &mut self,
        namespace: Option<String>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.namespace = namespace;
        self.clear_selection(cx);
        self.remember();
        self.load_table(cx);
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

    /// Re-reads the table (`resource.list`).
    pub(crate) fn load_table(&mut self, cx: &mut Context<Self>) {
        let Some(context) = self.context.clone() else {
            return;
        };
        let kind = self.kind();
        let mut input = json!({ "context": context, "kind": kind.arg, "limit": 2000 });
        match &self.namespace {
            Some(ns) => input["namespace"] = json!(ns),
            None => input["all_namespaces"] = json!(true),
        }
        self.table_seq += 1;
        let seq = self.table_seq;
        self.table_loading = true;
        self.last_refresh = Instant::now();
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
                        ui::grid::set_data(&this.grid, model::grid_of(&table), cx);
                        this.table = Some(table);
                        this.table_error = None;
                        this.reselect(cx);
                    }
                    Err(e) => this.table_error = Some(error_text(&e)),
                }
                cx.notify();
            })
            .ok();
        });
        self.push(task);
    }

    /// After a reload, selects the picked object's row again (it may have
    /// moved), or drops the selection if it is gone.
    fn reselect(&mut self, cx: &mut Context<Self>) {
        let Some(picked) = self.picked.clone() else {
            return;
        };
        let row = self.table.as_ref().and_then(|table| {
            (0..table.rows.len())
                .find(|row| model::picked(table, picked.kind, *row) == Some(picked.clone()))
        });
        match row {
            Some(row) => ui::grid::select_row(&self.grid, row, cx),
            None => self.clear_selection(cx),
        }
    }

    /// The grid's selection moved: show the object on its row.
    fn on_grid_changed(&mut self, cx: &mut Context<Self>) {
        let row = match ui::grid::selection(&self.grid, cx) {
            GridSelection::Row(row) | GridSelection::Cell(row, _) => row,
            GridSelection::None => return,
        };
        self.pick_row(row, cx);
    }

    /// Shows the object on `row` of the table.
    pub(crate) fn pick_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(table) = &self.table else {
            return;
        };
        let picked = model::picked(table, self.kind(), row);
        if picked.is_none() || picked == self.picked {
            return;
        }
        self.picked = picked;
        if !Tab::of(self.kind().kind).contains(&self.tab) {
            self.tab = Tab::Yaml;
        }
        self.load_detail(true, cx);
        cx.notify();
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.picked = None;
        self.detail = Detail {
            seq: self.detail.seq + 1,
            ..Detail::default()
        };
        self.follow = false;
        cx.notify();
    }

    // ---- Refreshing -------------------------------------------------------

    pub(crate) fn refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        self.load_contexts(cx);
        self.load_forwards(cx);
        match self.view {
            View::Resources => {
                self.load_table(cx);
                if self.picked.is_some() {
                    self.load_detail(false, cx);
                }
            }
            View::Forwards | View::Apply => {}
        }
    }

    fn toggle_auto_refresh(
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
        let entries = commands::entries(self.specs.as_deref().unwrap_or_default());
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
            UiCommand::Refresh => self.refresh(&Refresh, window, cx),
            UiCommand::ToggleAutoRefresh => {
                self.toggle_auto_refresh(&ToggleAutoRefresh, window, cx);
            }
            UiCommand::Resources => self.show(View::Resources, cx),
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
        let api = self.api.clone();
        let list = self.list.as_ref();
        let context = self.context.clone();
        let settings = cx.new(|cx| CapstanSettings::new(api, list, context.as_deref(), cx));
        let frame = settings.read(cx).frame.clone();
        cx.subscribe_in(
            &frame,
            window,
            |this, _, event: &SettingsEvent, window, cx| {
                let SettingsEvent::Reconnect(target) = event;
                this.reconnect(target.clone(), window, cx);
            },
        )
        .detach();
        cx.subscribe_in(
            &settings,
            window,
            |this, _, event: &CapstanSettingsEvent, _, cx| {
                let CapstanSettingsEvent::Retagged(_) = event;
                this.load_contexts(cx);
            },
        )
        .detach();
        let focus = settings.read(cx).focus_handle(cx);
        ui::open_view_dialog(settings.into(), focus, window, cx);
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
