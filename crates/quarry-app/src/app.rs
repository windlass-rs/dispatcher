//! The main window: the connection tree, the SQL editor over the results,
//! the status bar and the approval cards. `QuarryApp` holds the backend
//! handle ([`Api`]) and listens to its events, so approvals an agent
//! raises in the daemon show up here at once.
//!
//! Every change is a registry action: `query.run`, `query.explain`,
//! `query.save`, `approval.respond`, or any action from the palette.

use std::path::{Path, PathBuf};

use futures::StreamExt as _;
use gpui::{
    App, AppContext as _, Bounds, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, QuitMode, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, TaskExt as _, Window, WindowBounds,
    WindowOptions, div, px, size,
};
use quarry_core::{
    QuarryEvent,
    actions::{QueryExplainOutput, QueryGetOutput, QueryRunOutput, QuerySaveOutput},
};
use serde_json::{Value, json};
use windlass_core::{
    action::{ActionSpec, SideEffect},
    known_roots::ListKnownRootsOutput,
};
use windlass_ui::{
    approvals::{self as dock, ApprovalEvent, ApprovalStack, DockCorner},
    palette::{Palette, PaletteChosen, PaletteEntry, skeleton},
    settings::short_path,
    status,
    theme::{self, TextScale as _},
    top_bar::{ContextPill, TopBar},
};

use crate::{
    actions::{
        self, APP_CONTEXT, ExplainStatement, FocusApprovals, OpenCommandPalette, OpenSettings,
        OpenWorkspace, Quit, Refresh, RunStatement, SaveQuery, ToggleSidebar,
    },
    api::{Api, Target, root_arg},
    config,
    editor::{EditorEvent, SqlEditor},
    palette::{self as commands, Command, InputContext, Pick, UiCommand},
    results::{Results, ResultsEvent},
    settings::{self, SettingsEvent},
    sidebar::{ActiveConnection, Sidebar, SidebarEvent},
    ui::{self, NoticeKind},
};

/// Starts the app and opens the main window. Returns when the app quits.
pub fn run() {
    let api = match crate::api::connect(&format!("app-{}", std::process::id())) {
        Ok(api) => api,
        Err(e) => {
            eprintln!("quarry: {e}");
            std::process::exit(1);
        }
    };
    let roots = startup_workspaces();
    gpui_platform::application()
        .with_assets(ui::assets())
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            init(cx);
            set_menus(cx);
            open_main_window(api, roots, cx);
        });
}

/// The tree's workspaces at startup: the first argument (or
/// `QUARRY_WORKSPACE`, or the one around the current directory) first, then
/// the ones shown last time. The ones approved for agents follow once
/// `workspace.list` answers ([`QuarryApp::load_known_workspaces`]).
fn startup_workspaces() -> Vec<PathBuf> {
    let first = std::env::args_os()
        .nth(1)
        .or_else(|| std::env::var_os("QUARRY_WORKSPACE"))
        .map(PathBuf::from)
        .map(|p| std::path::absolute(&p).unwrap_or(p))
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .and_then(|cwd| quarry_core::workspace::find_root(&cwd))
        });
    let mut roots: Vec<PathBuf> = Vec::new();
    for root in first.into_iter().chain(config::workspaces()) {
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    roots
}

/// Registers the widget library, theme, keymap and app-level actions.
pub fn init(cx: &mut App) {
    ui::init(cx);
    actions::bind_keys(cx);
    cx.on_action(|_: &Quit, cx| cx.quit());
}

fn set_menus(cx: &mut App) {
    cx.set_menus([gpui::Menu {
        name: "Quarry".into(),
        items: vec![
            gpui::MenuItem::action("Settings…", OpenSettings),
            gpui::MenuItem::separator(),
            gpui::MenuItem::action("Quit Quarry", Quit),
        ],
        disabled: false,
    }]);
}

fn open_main_window(api: Api, roots: Vec<PathBuf>, cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(720.), px(480.))),
        ..ui::integrated_window_options("Quarry")
    };
    cx.open_window(options, |window, cx| {
        let app = cx.new(|cx| QuarryApp::new(api, true, roots, window, cx));
        let focus = app.read(cx).focus_handle.clone();
        focus.focus(window, cx);
        ui::root(app, window, cx)
    })
    .detach_and_log_err(cx);
}

pub struct QuarryApp {
    focus_handle: FocusHandle,
    api: Api,
    /// Writes the tree's workspaces to the app config (off in tests).
    remember: bool,
    pub(crate) sidebar: Entity<Sidebar>,
    pub(crate) editor: Entity<SqlEditor>,
    pub(crate) results: Entity<Results>,
    pub(crate) approvals: Entity<ApprovalStack>,
    specs: Option<Vec<ActionSpec>>,
    sidebar_visible: bool,
    /// Every notification shown, for tests.
    pub(crate) notices: Vec<String>,
    tasks: Vec<Task<()>>,
    _events: Task<()>,
}

impl QuarryApp {
    pub fn new(
        api: Api,
        remember: bool,
        roots: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sidebar = cx.new(|_| Sidebar::new(api.clone()));
        let editor = cx.new(|cx| SqlEditor::new(window, cx));
        let results = cx.new(|cx| Results::new(window, cx));
        let approvals = cx.new(|_| crate::approvals::stack(api.clone()));
        cx.subscribe_in(&sidebar, window, Self::on_sidebar_event)
            .detach();
        // The top bar's pills and the status bar read the tree and the
        // editor.
        cx.observe(&sidebar, |_, _, cx| cx.notify()).detach();
        cx.observe(&editor, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(
            &editor,
            window,
            |this, _, event: &EditorEvent, window, cx| {
                let EditorEvent::Run = event;
                this.run_statement(&RunStatement, window, cx);
            },
        )
        .detach();
        cx.subscribe_in(
            &results,
            window,
            |this, _, event: &ResultsEvent, window, cx| {
                let ResultsEvent::Copied(message) = event;
                this.notify(NoticeKind::Info, message.clone(), window, cx);
            },
        )
        .detach();
        cx.subscribe_in(
            &approvals,
            window,
            |this, _, event: &ApprovalEvent, window, cx| match event {
                ApprovalEvent::Error(message) => {
                    this.notify(NoticeKind::Error, message.clone(), window, cx);
                }
                ApprovalEvent::Added(_) | ApprovalEvent::Removed(_) => cx.notify(),
            },
        )
        .detach();
        // Approvals raised before this window opened.
        approvals.update(cx, |a, cx| a.resync(window, cx));
        let first = roots.first().cloned();
        sidebar.update(cx, |s, cx| {
            for root in roots {
                let expand = Some(&root) == first.as_ref();
                s.add_workspace(root, expand, cx);
            }
        });
        let events = Self::listen(api.clone(), window, cx);
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            api,
            remember,
            sidebar,
            editor,
            results,
            approvals,
            specs: None,
            sidebar_visible: true,
            notices: Vec::new(),
            tasks: Vec::new(),
            _events: events,
        };
        this.load_specs(cx);
        this.load_known_workspaces(cx);
        this
    }

    /// Adds the workspaces the user approved for agents (`workspace.list`)
    /// to the tree, collapsed, after the ones it shows.
    fn load_known_workspaces(&mut self, cx: &mut Context<Self>) {
        let list = self
            .api
            .call::<ListKnownRootsOutput>("workspace.list", json!({}));
        let task = cx.spawn(async move |this, cx| {
            let Ok(list) = list.await else {
                return;
            };
            this.update(cx, |this, cx| {
                let shown: Vec<PathBuf> = this
                    .sidebar
                    .read(cx)
                    .roots()
                    .iter()
                    .map(|r| std::fs::canonicalize(r).unwrap_or_else(|_| r.clone()))
                    .collect();
                for known in list.workspaces {
                    let root = PathBuf::from(known.root);
                    if !shown.contains(&root) {
                        this.sidebar
                            .update(cx, |s, cx| s.add_workspace(root, false, cx));
                    }
                }
            })
            .ok();
        });
        self.push(task);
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
                    eprintln!("quarry: cannot subscribe to events: {}", e.message);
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

    fn on_backend_event(
        &mut self,
        event: &QuarryEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.approvals
            .update(cx, |a, cx| a.on_event(event, window, cx));
    }

    fn on_sidebar_event(
        &mut self,
        _: &Entity<Sidebar>,
        event: &SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SidebarEvent::ConnectionSelected(connection) => {
                let connection = connection.clone();
                self.editor
                    .update(cx, |e, cx| e.set_connection(connection, cx));
            }
            SidebarEvent::ConnectionsLoaded { first } => {
                if self.editor.read(cx).connection.is_none()
                    && let Some(first) = first.clone()
                {
                    self.editor.update(cx, |e, cx| e.set_connection(first, cx));
                }
            }
            SidebarEvent::TablePicked { table, .. } => {
                if self.editor.read(cx).text(cx).trim().is_empty() {
                    let sql = format!("SELECT * FROM {table} LIMIT 100;");
                    self.editor
                        .update(cx, |e, cx| e.set_text(sql, None, window, cx));
                }
            }
            SidebarEvent::OpenQuery { root, name } => self.open_query(root, name, window, cx),
        }
        cx.notify();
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

    fn push(&mut self, task: Task<()>) {
        self.tasks.retain(|t| !t.is_ready());
        self.tasks.push(task);
    }

    /// The connection the editor runs on, or a notice saying there is none.
    fn connection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<ActiveConnection> {
        let connection = self.editor.read(cx).connection.clone();
        if connection.is_none() {
            self.notify(
                NoticeKind::Warning,
                "Pick a connection in the tree first",
                window,
                cx,
            );
        }
        connection
    }

    // ---- Running ---------------------------------------------------------

    pub(crate) fn run_statement(
        &mut self,
        _: &RunStatement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(connection) = self.connection(window, cx) else {
            return;
        };
        let sql = self.editor.read(cx).statement(cx);
        if sql.is_empty() {
            return;
        }
        let input = json!({
            "workspace": root_arg(&connection.root),
            "connection": connection.name,
            "sql": sql,
        });
        self.run_query(input, window, cx);
    }

    /// `query.run` with `input`; the rows (or the error) go to the results.
    fn run_query(&mut self, input: Value, window: &mut Window, cx: &mut Context<Self>) {
        self.results.update(cx, |r, cx| r.running("Running", cx));
        // The connection it ran on, whose schema a DDL statement changed.
        let ran_on = input["workspace"]
            .as_str()
            .zip(input["connection"].as_str())
            .map(|(root, name)| (PathBuf::from(root), name.to_owned()));
        let call = self.api.call::<QueryRunOutput>("query.run", input);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            this.update_in(cx, |this, _, cx| match result {
                Ok(out) => {
                    let changed_schema = out.kind == quarry_core::StatementKind::Ddl;
                    this.results.update(cx, |r, cx| r.show_rows(out, cx));
                    if changed_schema {
                        this.sidebar
                            .update(cx, |s, cx| s.refresh_after_run(ran_on.as_ref(), cx));
                    }
                }
                Err(e) => this
                    .results
                    .update(cx, |r, cx| r.show_error(error_text(&e), cx)),
            })
            .ok();
        });
        self.push(task);
    }

    fn explain_statement(
        &mut self,
        _: &ExplainStatement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(connection) = self.connection(window, cx) else {
            return;
        };
        let sql = self.editor.read(cx).statement(cx);
        if sql.is_empty() {
            return;
        }
        self.explain(
            json!({
                "workspace": root_arg(&connection.root),
                "connection": connection.name,
                "sql": sql,
            }),
            window,
            cx,
        );
    }

    fn explain(&mut self, input: Value, window: &mut Window, cx: &mut Context<Self>) {
        self.results.update(cx, |r, cx| r.running("Explaining", cx));
        let call = self.api.call::<QueryExplainOutput>("query.explain", input);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            this.update(cx, |this, cx| {
                this.results.update(cx, |r, cx| match result {
                    Ok(out) => r.show_plan(out.kind.as_str().to_owned(), out.plan.text, cx),
                    Err(e) => r.show_error(error_text(&e), cx),
                });
            })
            .ok();
        });
        self.push(task);
    }

    // ---- Saved queries ---------------------------------------------------

    fn save_query(&mut self, _: &SaveQuery, window: &mut Window, cx: &mut Context<Self>) {
        let Some(connection) = self.connection(window, cx) else {
            return;
        };
        let (sql, saved_as) = {
            let editor = self.editor.read(cx);
            (editor.text(cx), editor.saved_as.clone())
        };
        if sql.trim().is_empty() {
            self.notify(NoticeKind::Warning, "Nothing to save", window, cx);
            return;
        }
        if let Some(name) = saved_as {
            self.save_as(connection.root, name, sql, true, window, cx);
            return;
        }
        let input = ui::text_input("reports/active-users", "", window, cx);
        let owner = cx.weak_entity();
        ui::open_text_dialog(
            "Save query".into(),
            "Saved as queries/<name>.sql in the workspace. A leading `--` comment becomes its \
             description."
                .into(),
            "Save".into(),
            input,
            std::rc::Rc::new(move |name, window, cx| {
                let (root, sql) = (connection.root.clone(), sql.clone());
                owner
                    .update(cx, |this, cx| {
                        this.save_as(root, name, sql, false, window, cx)
                    })
                    .ok();
            }),
            window,
            cx,
        );
    }

    fn save_as(
        &mut self,
        root: PathBuf,
        name: String,
        sql: String,
        overwrite: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let call = self.api.call::<QuerySaveOutput>(
            "query.save",
            json!({
                "workspace": root_arg(&root),
                "name": name,
                "sql": sql,
                "overwrite": overwrite,
            }),
        );
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(out) => {
                    let name = out.name.clone();
                    this.editor.update(cx, |e, cx| {
                        e.saved_as = Some(name);
                        cx.notify();
                    });
                    this.sidebar
                        .update(cx, |s, cx| s.refresh_queries(&root, cx));
                    this.notify(
                        NoticeKind::Success,
                        format!("Saved {}", out.path),
                        window,
                        cx,
                    );
                }
                Err(e) => {
                    this.notify(
                        NoticeKind::Error,
                        format!("query.save: {}", error_text(&e)),
                        window,
                        cx,
                    );
                }
            })
            .ok();
        });
        self.push(task);
    }

    /// Opens a saved query in the editor (`query.get`).
    fn open_query(&mut self, root: &Path, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let call = self.api.call::<QueryGetOutput>(
            "query.get",
            json!({ "workspace": root_arg(root), "name": name }),
        );
        let name = name.to_owned();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(query) => {
                    this.editor.update(cx, |e, cx| {
                        e.set_text(query.sql, Some(query.name), window, cx)
                    });
                    let editor = this.editor.clone();
                    window.defer(cx, move |window, cx| {
                        let focus =
                            gpui::Focusable::focus_handle(editor.read(cx).editor.read(cx), cx);
                        focus.focus(window, cx);
                    });
                }
                Err(e) => this.notify(
                    NoticeKind::Error,
                    format!("Cannot open {name}: {}", error_text(&e)),
                    window,
                    cx,
                ),
            })
            .ok();
        });
        self.push(task);
    }

    // ---- Workspaces ------------------------------------------------------

    fn prompt_workspace(&mut self, _: &OpenWorkspace, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open Workspace".into()),
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await
                && let Some(path) = paths.into_iter().next()
            {
                this.update(cx, |this, cx| this.add_workspace(path, cx))
                    .ok();
            }
        });
        self.push(task);
    }

    pub(crate) fn add_workspace(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |s, cx| s.add_workspace(root, true, cx));
        if self.remember {
            config::remember_workspaces(&self.sidebar.read(cx).roots());
        }
    }

    fn refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |s, cx| s.refresh(cx));
    }

    // ---- Palette, settings and the rest ----------------------------------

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
            UiCommand::Run => self.run_statement(&RunStatement, window, cx),
            UiCommand::Explain => self.explain_statement(&ExplainStatement, window, cx),
            UiCommand::Save => self.save_query(&SaveQuery, window, cx),
            UiCommand::OpenWorkspace => self.prompt_workspace(&OpenWorkspace, window, cx),
            UiCommand::SwitchConnection => self.pick_connection(window, cx),
            UiCommand::SwitchWorkspace => self.pick_workspace(window, cx),
            UiCommand::Refresh => self.refresh(&Refresh, window, cx),
            UiCommand::ToggleSidebar => self.toggle_sidebar(&ToggleSidebar, window, cx),
            UiCommand::FocusApprovals => self.focus_approvals(&FocusApprovals, window, cx),
            UiCommand::Settings => self.open_settings(&OpenSettings, window, cx),
        }
    }

    /// The connection pill's picker: every connection the tree loaded.
    fn pick_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = commands::connection_entries(&self.sidebar.read(cx).workspaces);
        self.open_picker(entries, window, cx);
    }

    /// The workspace pill's picker: the tree's workspaces and Open
    /// Workspace….
    fn pick_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = commands::workspace_entries(&self.sidebar.read(cx).workspaces);
        self.open_picker(entries, window, cx);
    }

    fn open_picker(
        &mut self,
        entries: Vec<PaletteEntry<Pick>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let palette = cx.new(|cx| Palette::new(entries, window, cx));
        cx.subscribe_in(
            &palette,
            window,
            |this, _, PaletteChosen(entry), window, cx| {
                ui::close_dialog(window, cx);
                this.picked(entry.command.clone(), window, cx);
            },
        )
        .detach();
        let focus = palette.read(cx).state().read(cx).focus_handle(cx);
        ui::open_view_dialog(palette.into(), focus, window, cx);
    }

    fn picked(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        match pick {
            Pick::Connection(connection) => {
                self.editor
                    .update(cx, |e, cx| e.set_connection(connection, cx));
            }
            Pick::Workspace(root) => {
                self.sidebar
                    .update(cx, |s, cx| s.add_workspace(root.clone(), true, cx));
                // Its first connection not tagged prod, if it has loaded.
                let first = self
                    .sidebar
                    .read(cx)
                    .workspaces
                    .iter()
                    .find(|w| w.root == root)
                    .and_then(|w| {
                        let list = w.connections.loaded()?;
                        let c = list.iter().find(|c| !c.summary.prod).or(list.first())?;
                        Some(ActiveConnection {
                            root: root.clone(),
                            name: c.summary.name.clone(),
                            engine: c.summary.engine,
                            prod: c.summary.prod,
                        })
                    });
                if let Some(first) = first {
                    self.editor.update(cx, |e, cx| e.set_connection(first, cx));
                }
            }
            Pick::OpenWorkspace => self.prompt_workspace(&OpenWorkspace, window, cx),
        }
        cx.notify();
    }

    /// Runs a registry action from the palette. Its input starts with what
    /// the window knows (workspace, connection, the statement); a read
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
        let (connection, statement, saved_as) = {
            let editor = self.editor.read(cx);
            (
                editor.connection.clone(),
                editor.statement(cx),
                editor.saved_as.clone(),
            )
        };
        let workspace = connection
            .as_ref()
            .map(|c| c.root.clone())
            .or_else(|| self.sidebar.read(cx).roots().into_iter().next());
        let context = InputContext {
            workspace: workspace.as_deref(),
            connection: connection.as_ref().map(|c| c.name.as_str()),
            sql: Some(statement.as_str()),
            query: saved_as.as_deref(),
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

    /// Runs `id` with `input` as this window; `query.run` and
    /// `query.explain` show in the results, anything else in a notice.
    fn invoke(&mut self, id: String, input: Value, window: &mut Window, cx: &mut Context<Self>) {
        match id.as_str() {
            "query.run" => return self.run_query(input, window, cx),
            "query.explain" => return self.explain(input, window, cx),
            _ => {}
        }
        let call = self.api.invoke(&id, input);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(output) => {
                    if id.starts_with("connection.")
                        || id.starts_with("query.")
                        || id.starts_with("workspace.")
                    {
                        this.sidebar.update(cx, |s, cx| s.refresh(cx));
                    }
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
        let roots = self.sidebar.read(cx).roots();
        let settings = cx.new(|cx| settings::new(api, &roots, cx));
        cx.subscribe_in(
            &settings,
            window,
            |this, _, event: &SettingsEvent, window, cx| {
                let SettingsEvent::Reconnect(target) = event;
                this.reconnect(target.clone(), window, cx);
            },
        )
        .detach();
        windlass_ui::settings::open_dialog(settings, window, cx);
    }

    /// Moves every call to `target`, then re-reads what the new backend
    /// knows (approvals, the tree, the specs).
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
                    this.sidebar.update(cx, |s, cx| s.refresh(cx));
                    this.load_specs(cx);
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

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_visible = !self.sidebar_visible;
        cx.notify();
    }

    fn focus_approvals(&mut self, _: &FocusApprovals, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(focus) = self.approvals.read(cx).first_focus() {
            focus.focus(window, cx);
        }
    }

    // ---- Rendering -------------------------------------------------------

    /// The workspace the window works in: the active connection's, else
    /// the tree's first.
    fn current_workspace(&self, cx: &App) -> Option<(String, PathBuf)> {
        let sidebar = self.sidebar.read(cx);
        let root = self
            .editor
            .read(cx)
            .connection
            .as_ref()
            .map(|c| c.root.clone())
            .or_else(|| sidebar.roots().into_iter().next())?;
        let label = sidebar
            .workspaces
            .iter()
            .find(|w| w.root == root)
            .map(crate::model::WorkspaceNode::label)
            .unwrap_or_else(|| root.display().to_string());
        Some((label, root))
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> TopBar {
        let pending = self.approvals.read(cx).count();
        let workspace = match self.current_workspace(cx) {
            Some((label, root)) => {
                ContextPill::new("workspace-pill", label).tooltip(root.display().to_string())
            }
            None => ContextPill::new("workspace-pill", "Open a workspace"),
        }
        .on_click(cx.listener(|this, _, window, cx| this.pick_workspace(window, cx)));
        let connection = match &self.editor.read(cx).connection {
            Some(c) => {
                let pill = ContextPill::new(
                    "connection-pill",
                    format!("{} · {}", c.name, c.engine.as_str()),
                );
                if c.prod {
                    pill.chip("PROD").danger(true)
                } else {
                    pill
                }
            }
            None => ContextPill::new("connection-pill", "No connection"),
        }
        .on_click(cx.listener(|this, _, window, cx| this.pick_connection(window, cx)));
        TopBar::new("quarry")
            .integrated(true)
            .pill(workspace)
            .separator()
            .pill(connection)
            .search_label("Search or run a command")
            .on_search(|_, window, cx| window.dispatch_action(Box::new(OpenCommandPalette), cx))
            .approvals(pending, |_, window, cx| {
                window.dispatch_action(Box::new(FocusApprovals), cx)
            })
            .on_settings(|_, window, cx| window.dispatch_action(Box::new(OpenSettings), cx))
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let note = SharedString::from(self.api.note());
        let sidebar = self.sidebar.read(cx);
        let connection = self.editor.read(cx).connection.clone();
        // The row under the mouse, else the active connection's status.
        let detail = sidebar.hover_note().or_else(|| {
            let c = connection.as_ref()?;
            let ws = sidebar.workspaces.iter().find(|w| w.root == c.root)?;
            let status = &ws.connection(&c.name)?.status;
            Some(status.describe())
        });
        let where_ = match &connection {
            Some(c) => format!("{} · {}", c.name, c.engine.as_str()),
            None => "no connection".to_owned(),
        };
        let workspace = self.current_workspace(cx).map(|(_, root)| {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let full = SharedString::from(root.display().to_string());
            div()
                .id("status-workspace")
                .flex_none()
                .child(short_path(&root, home.as_deref()))
                .tooltip(move |window, cx| ui::text_tooltip(full.clone(), window, cx))
        });
        status::bar(cx)
            .child(status::backend_indicator(self.api.mode(), note, cx))
            .child(div().flex_none().text_color(theme::TEXT_2).child(where_))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .children(detail.map(|d| ui::truncated("status-detail", d).flex_1())),
            )
            .children(workspace)
    }
}

/// An action error for the user ([`crate::model::error_text`]).
pub use crate::model::error_text;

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

impl Focusable for QuarryApp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for QuarryApp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = div().flex_1().min_h_0().child(
            ui::h_resizable("main")
                .child(
                    ui::resizable_panel()
                        .visible(self.sidebar_visible)
                        .size(px(280.))
                        .size_range(px(200.)..px(560.))
                        .child(self.sidebar.clone()),
                )
                .child(
                    ui::resizable_panel().child(
                        ui::v_resizable("editor-results")
                            .child(
                                ui::resizable_panel()
                                    .size(px(300.))
                                    .size_range(px(140.)..px(2000.))
                                    .child(self.editor.clone()),
                            )
                            .child(
                                ui::resizable_panel()
                                    .size_range(px(140.)..px(2000.))
                                    .child(self.results.clone()),
                            ),
                    ),
                ),
        );
        let top_bar = self.render_top_bar(cx);
        let status_bar = self.render_status_bar(cx).into_any_element();
        ui::v_flex()
            .id("quarry-app")
            .key_context(APP_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::run_statement))
            .on_action(cx.listener(Self::explain_statement))
            .on_action(cx.listener(Self::save_query))
            .on_action(cx.listener(Self::prompt_workspace))
            .on_action(cx.listener(Self::refresh))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::open_command_palette))
            .on_action(cx.listener(Self::focus_approvals))
            .on_action(cx.listener(Self::open_settings))
            .relative()
            .size_full()
            .bg(theme::BG)
            .text_color(theme::TEXT)
            .font_family(theme::FONT_FAMILY)
            .text_body()
            .child(top_bar)
            .child(body)
            .child(status_bar)
            // Non-modal: the rest of the window stays usable.
            .child(dock::dock(self.approvals.clone(), DockCorner::BottomLeft))
    }
}

#[cfg(test)]
mod tests;
