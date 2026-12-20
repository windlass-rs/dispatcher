//! The connection tree: workspaces, their connections (with
//! `connection.test` status), each connection's schema (tables, columns,
//! indexes from `schema.describe`) and the saved queries (`query.list`).
//! Everything loads lazily, when a node is first expanded.
//!
//! A connection through Capstan (`via`) is never connected on the
//! window's own initiative: connecting asks Capstan for a port forward,
//! which Capstan may put to its user, and opening a window is no reason to
//! ask. It shows "not connected" until the user expands it (or runs a
//! query on it); a failure there can be retried by clicking again.

use std::path::{Path, PathBuf};

use gpui::{
    Context, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use quarry_core::{
    Engine,
    actions::{ConnectionListOutput, ConnectionTestOutput, QueryListOutput, SchemaDescribeOutput},
};
use serde_json::json;

use crate::{
    api::{Api, root_arg},
    model::{self, ConnNode, ConnStatus, Load, NodeId, Row, RowKind, TableNode, WorkspaceNode},
    ui::{self, ActiveTheme as _, Icon, IconName, Sizable as _},
};

/// The connection the editor runs on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveConnection {
    pub root: PathBuf,
    pub name: String,
    pub engine: Engine,
    pub prod: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarEvent {
    /// A connection was picked: the editor runs on it.
    ConnectionSelected(ActiveConnection),
    /// A saved query was picked: open it in the editor.
    OpenQuery { root: PathBuf, name: String },
    /// A table was picked: the editor may start with a query on it.
    TablePicked {
        connection: ActiveConnection,
        table: String,
    },
    /// A workspace's connections arrived; `first` is its first one not
    /// tagged prod (else its first).
    ConnectionsLoaded { first: Option<ActiveConnection> },
}

pub struct Sidebar {
    api: Api,
    pub(crate) workspaces: Vec<WorkspaceNode>,
    selected: Option<NodeId>,
    tasks: Vec<Task<()>>,
}

impl EventEmitter<SidebarEvent> for Sidebar {}

impl Sidebar {
    pub fn new(api: Api) -> Self {
        Self {
            api,
            workspaces: Vec::new(),
            selected: None,
            tasks: Vec::new(),
        }
    }

    pub fn roots(&self) -> Vec<PathBuf> {
        self.workspaces.iter().map(|w| w.root.clone()).collect()
    }

    pub fn rows(&self) -> Vec<Row> {
        model::rows(&self.workspaces)
    }

    fn workspace_mut(&mut self, root: &Path) -> Option<&mut WorkspaceNode> {
        self.workspaces.iter_mut().find(|w| w.root == root)
    }

    /// Adds `root` (if new) and, with `expand`, opens it.
    pub fn add_workspace(&mut self, root: PathBuf, expand: bool, cx: &mut Context<Self>) {
        if self.workspace_mut(&root).is_none() {
            self.workspaces.push(WorkspaceNode::new(root.clone()));
        }
        if expand {
            self.expand_workspace(&root, cx);
        }
        cx.notify();
    }

    fn expand_workspace(&mut self, root: &Path, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace_mut(root) else {
            return;
        };
        ws.expanded = true;
        let load_connections = ws.connections.is_idle();
        let load_queries = ws.queries.is_idle();
        if load_connections {
            self.load_connections(root.to_path_buf(), cx);
        }
        if load_queries {
            self.load_queries(root.to_path_buf(), cx);
        }
    }

    /// Re-reads every expanded workspace (connections, saved queries and
    /// the schemas shown, except those through Capstan: see the module
    /// docs).
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.refresh_after_run(None, cx);
    }

    /// [`refresh`](Self::refresh) after a statement changed the schema of
    /// `ran_on` (workspace, connection): its schema is re-read too, even
    /// through Capstan, since the user just used it.
    pub fn refresh_after_run(
        &mut self,
        ran_on: Option<&(PathBuf, String)>,
        cx: &mut Context<Self>,
    ) {
        let roots: Vec<PathBuf> = self
            .workspaces
            .iter()
            .filter(|w| w.expanded)
            .map(|w| w.root.clone())
            .collect();
        for root in roots {
            let name = ran_on
                .filter(|(r, _)| *r == root)
                .map(|(_, name)| name.clone());
            self.load_connections_with(root.clone(), name, cx);
            self.load_queries(root, cx);
        }
    }

    /// Re-reads one workspace's saved queries (after `query.save`).
    pub fn refresh_queries(&mut self, root: &Path, cx: &mut Context<Self>) {
        if self.workspace_mut(root).is_some() {
            self.load_queries(root.to_path_buf(), cx);
        }
    }

    fn load_connections(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        self.load_connections_with(root, None, cx);
    }

    /// Lists `root`'s connections, tests those not through Capstan and
    /// re-reads the schemas shown (through Capstan: only `used`'s).
    fn load_connections_with(
        &mut self,
        root: PathBuf,
        used: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(ws) = self.workspace_mut(&root)
            && !matches!(ws.connections, Load::Loaded(_))
        {
            ws.connections = Load::Loading;
        }
        let call = self.api.call::<ConnectionListOutput>(
            "connection.list",
            json!({ "workspace": root_arg(&root) }),
        );
        let task = cx.spawn(async move |this, cx| {
            let result = call.await;
            this.update(cx, |this, cx| {
                let mut test = Vec::new();
                let mut reload = Vec::new();
                if let Some(ws) = this.workspace_mut(&root) {
                    match result {
                        Ok(out) => {
                            ws.name = Some(out.workspace);
                            // Keep what was open across a refresh.
                            let old = std::mem::take(&mut ws.connections);
                            let mut old = match old {
                                Load::Loaded(list) => list,
                                _ => Vec::new(),
                            };
                            let list = out
                                .connections
                                .into_iter()
                                .map(|summary| {
                                    let previous = old
                                        .iter()
                                        .position(|c| c.summary.name == summary.name)
                                        .map(|ix| old.remove(ix));
                                    let expanded = previous.as_ref().is_some_and(|p| p.expanded);
                                    let via = summary.via.is_some();
                                    let used = used.as_deref() == Some(summary.name.as_str());
                                    if expanded && (!via || used) {
                                        reload.push(summary.name.clone());
                                    }
                                    // Through Capstan: never tested from here
                                    // (module docs); what it was stays.
                                    let status = match &previous {
                                        Some(p) if via => p.status.clone(),
                                        _ => ConnStatus::initial(&summary),
                                    };
                                    if !via {
                                        test.push(summary.name.clone());
                                    }
                                    ConnNode {
                                        summary,
                                        expanded,
                                        status,
                                        tables: previous.map(|p| p.tables).unwrap_or_default(),
                                    }
                                })
                                .collect();
                            ws.connections = Load::Loaded(list);
                        }
                        Err(e) => ws.connections = Load::Failed(e.message),
                    }
                }
                let first = this
                    .workspaces
                    .iter()
                    .find(|w| w.root == root)
                    .and_then(|w| w.connections.loaded())
                    // Prefer a connection not tagged prod.
                    .and_then(|list| list.iter().find(|c| !c.summary.prod).or(list.first()))
                    .map(|c| ActiveConnection {
                        root: root.clone(),
                        name: c.summary.name.clone(),
                        engine: c.summary.engine,
                        prod: c.summary.prod,
                    });
                cx.emit(SidebarEvent::ConnectionsLoaded { first });
                for name in test {
                    this.test_connection(root.clone(), name, cx);
                }
                for name in reload {
                    this.load_schema(root.clone(), name, cx);
                }
                cx.notify();
            })
            .ok();
        });
        self.push(task);
    }

    fn load_queries(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        if let Some(ws) = self.workspace_mut(&root)
            && !matches!(ws.queries, Load::Loaded(_))
        {
            ws.queries = Load::Loading;
        }
        let call = self
            .api
            .call::<QueryListOutput>("query.list", json!({ "workspace": root_arg(&root) }));
        let task = cx.spawn(async move |this, cx| {
            let result = call.await;
            this.update(cx, |this, cx| {
                if let Some(ws) = this.workspace_mut(&root) {
                    ws.queries = match result {
                        Ok(out) => Load::Loaded(out.queries),
                        Err(e) => Load::Failed(e.message),
                    };
                }
                cx.notify();
            })
            .ok();
        });
        self.push(task);
    }

    fn test_connection(&mut self, root: PathBuf, name: String, cx: &mut Context<Self>) {
        let call = self.api.call::<ConnectionTestOutput>(
            "connection.test",
            json!({ "workspace": root_arg(&root), "connection": name }),
        );
        let task = cx.spawn(async move |this, cx| {
            let result = call.await;
            this.update(cx, |this, cx| {
                if let Some(conn) = this
                    .workspace_mut(&root)
                    .and_then(|w| w.connection_mut(&name))
                {
                    conn.status = match result {
                        Ok(out) => ConnStatus::from_test(&out),
                        Err(e) => ConnStatus::Failed(model::error_text(&e)),
                    };
                }
                cx.notify();
            })
            .ok();
        });
        self.push(task);
    }

    fn load_schema(&mut self, root: PathBuf, name: String, cx: &mut Context<Self>) {
        if let Some(conn) = self
            .workspace_mut(&root)
            .and_then(|w| w.connection_mut(&name))
            && !matches!(conn.tables, Load::Loaded(_))
        {
            conn.tables = Load::Loading;
        }
        let call = self.api.call::<SchemaDescribeOutput>(
            "schema.describe",
            json!({ "workspace": root_arg(&root), "connection": name }),
        );
        let task = cx.spawn(async move |this, cx| {
            let result = call.await;
            this.update(cx, |this, cx| {
                if let Some(conn) = this
                    .workspace_mut(&root)
                    .and_then(|w| w.connection_mut(&name))
                {
                    conn.tables = match result {
                        Ok(out) => {
                            let open: Vec<String> = conn
                                .tables
                                .loaded()
                                .into_iter()
                                .flatten()
                                .filter(|t| t.expanded)
                                .map(|t| t.info.name.clone())
                                .collect();
                            Load::Loaded(
                                out.tables
                                    .into_iter()
                                    .map(|info| TableNode {
                                        expanded: open.contains(&info.name),
                                        info,
                                    })
                                    .collect(),
                            )
                        }
                        Err(e) => Load::Failed(model::error_text(&e)),
                    };
                }
                cx.notify();
            })
            .ok();
        });
        self.push(task);
    }

    /// Connects `name`, a connection through Capstan, on the user's
    /// request (expanding it, retrying): `connection.test` first, which
    /// asks Capstan for a forward (once), then its schema over that
    /// forward. A failure shows on the lamp and under the connection.
    fn connect(&mut self, root: PathBuf, name: String, cx: &mut Context<Self>) {
        let Some(conn) = self
            .workspace_mut(&root)
            .and_then(|w| w.connection_mut(&name))
        else {
            return;
        };
        if conn.status == ConnStatus::Testing {
            return;
        }
        conn.status = ConnStatus::Testing;
        conn.tables = Load::Loading;
        let call = self.api.call::<ConnectionTestOutput>(
            "connection.test",
            json!({ "workspace": root_arg(&root), "connection": name }),
        );
        let task = cx.spawn(async move |this, cx| {
            let result = call.await;
            this.update(cx, |this, cx| {
                let mut load = false;
                if let Some(conn) = this
                    .workspace_mut(&root)
                    .and_then(|w| w.connection_mut(&name))
                {
                    match result {
                        Ok(out) => {
                            conn.status = ConnStatus::from_test(&out);
                            load = true;
                        }
                        Err(e) => {
                            let text = model::error_text(&e);
                            conn.status = ConnStatus::Failed(text.clone());
                            conn.tables = Load::Failed(text);
                        }
                    }
                }
                if load {
                    this.load_schema(root.clone(), name.clone(), cx);
                }
                cx.notify();
            })
            .ok();
        });
        self.push(task);
        cx.notify();
    }

    /// Reads `name`'s schema, connecting it first when it goes through
    /// Capstan and isn't connected yet.
    fn open_connection(&mut self, root: &Path, name: &str, cx: &mut Context<Self>) {
        let needs_connect = self
            .workspace_mut(root)
            .and_then(|w| w.connection_mut(name))
            .is_some_and(|c| c.summary.via.is_some() && !matches!(c.status, ConnStatus::Ok { .. }));
        if needs_connect {
            self.connect(root.to_path_buf(), name.to_owned(), cx);
        } else {
            self.load_schema(root.to_path_buf(), name.to_owned(), cx);
        }
    }

    fn push(&mut self, task: Task<()>) {
        self.tasks.retain(|t| !t.is_ready());
        self.tasks.push(task);
    }

    fn active(&self, root: &Path, name: &str) -> Option<ActiveConnection> {
        let ws = self.workspaces.iter().find(|w| w.root == root)?;
        let conn = ws.connection(name)?;
        Some(ActiveConnection {
            root: root.to_path_buf(),
            name: name.to_owned(),
            engine: conn.summary.engine,
            prod: conn.summary.prod,
        })
    }

    /// A click on a row: select it, expand or collapse it, and tell the app.
    pub fn click(&mut self, id: &NodeId, cx: &mut Context<Self>) {
        self.selected = Some(id.clone());
        match id {
            NodeId::Workspace(root) => {
                let expanded = self.workspace_mut(root).is_some_and(|w| w.expanded);
                if expanded {
                    if let Some(ws) = self.workspace_mut(root) {
                        ws.expanded = false;
                    }
                } else {
                    self.expand_workspace(root, cx);
                }
            }
            NodeId::Connection(root, name) => {
                let mut load = false;
                if let Some(conn) = self
                    .workspace_mut(root)
                    .and_then(|w| w.connection_mut(name))
                {
                    conn.expanded = !conn.expanded;
                    load = conn.expanded && conn.tables.is_idle();
                }
                if load {
                    self.open_connection(root, name, cx);
                }
                if let Some(active) = self.active(root, name) {
                    cx.emit(SidebarEvent::ConnectionSelected(active));
                }
            }
            NodeId::Table(root, name, t) => {
                let mut picked = None;
                if let Some(conn) = self
                    .workspace_mut(root)
                    .and_then(|w| w.connection_mut(name))
                    && let Load::Loaded(tables) = &mut conn.tables
                    && let Some(table) = tables.get_mut(*t)
                {
                    table.expanded = !table.expanded;
                    picked = Some(match &table.info.schema {
                        Some(schema) => format!("{schema}.{}", table.info.name),
                        None => table.info.name.clone(),
                    });
                }
                if let (Some(table), Some(active)) = (picked, self.active(root, name)) {
                    cx.emit(SidebarEvent::ConnectionSelected(active.clone()));
                    cx.emit(SidebarEvent::TablePicked {
                        connection: active,
                        table,
                    });
                }
            }
            NodeId::Queries(root) => {
                if let Some(ws) = self.workspace_mut(root) {
                    ws.queries_expanded = !ws.queries_expanded;
                }
            }
            NodeId::Query(root, name) => cx.emit(SidebarEvent::OpenQuery {
                root: root.clone(),
                name: name.clone(),
            }),
            // A failed load's line: try again.
            NodeId::Note(parent) => match parent.as_ref() {
                NodeId::Connection(root, name) => {
                    let failed = self
                        .workspace_mut(root)
                        .and_then(|w| w.connection_mut(name))
                        .is_some_and(|c| matches!(c.tables, Load::Failed(_)));
                    if failed {
                        self.open_connection(root, name, cx);
                    }
                }
                NodeId::Workspace(root) => {
                    let failed = self
                        .workspace_mut(root)
                        .is_some_and(|w| matches!(w.connections, Load::Failed(_)));
                    if failed {
                        self.load_connections(root.clone(), cx);
                    }
                }
                NodeId::Queries(root) => {
                    let failed = self
                        .workspace_mut(root)
                        .is_some_and(|w| matches!(w.queries, Load::Failed(_)));
                    if failed {
                        self.load_queries(root.clone(), cx);
                    }
                }
                _ => {}
            },
            NodeId::Column(..) | NodeId::Index(..) => {}
        }
        cx.notify();
    }

    fn render_row(&self, ix: usize, row: Row, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let selected = self.selected.as_ref() == Some(&row.id);
        let id = row.id.clone();
        let icon = match row.kind {
            RowKind::Workspace => Some(IconName::FolderOpen),
            RowKind::Table | RowKind::View => Some(IconName::LayoutDashboard),
            RowKind::Queries => Some(IconName::Folder),
            RowKind::Query => Some(IconName::File),
            _ => None,
        };
        let lamp = row.status.as_ref().map(|status| {
            windlass_ui::status::lamp(match status {
                ConnStatus::Ok { .. } => theme.success,
                ConnStatus::Failed(_) => theme.danger,
                ConnStatus::Testing | ConnStatus::Unknown | ConnStatus::NotConnected => {
                    theme.muted_foreground
                }
            })
        });
        let tooltip: Option<SharedString> = match &row.status {
            Some(ConnStatus::Ok {
                version,
                elapsed_ms,
            }) => Some(format!("{version} · connected in {elapsed_ms} ms").into()),
            Some(ConnStatus::Failed(error)) => Some(error.clone().into()),
            Some(ConnStatus::NotConnected) => Some(
                "Through a Capstan port forward, not connected: expand it or run a query to \
                 connect (Capstan may ask you first)"
                    .into(),
            ),
            _ => None,
        };
        let label_color = match row.kind {
            RowKind::Error => theme.danger,
            RowKind::Loading => theme.muted_foreground,
            _ => theme.foreground,
        };
        ui::h_flex()
            .id(("tree-row", ix))
            .h(px(24.))
            .pl(px(8. + 14. * row.depth as f32))
            .pr_2()
            .gap_1p5()
            .text_sm()
            .cursor_pointer()
            .when(selected, |el| el.bg(theme.accent))
            .hover(|el| el.bg(theme.accent.opacity(0.5)))
            .child(
                div()
                    .w(px(12.))
                    .flex_none()
                    .children(row.expanded.map(|open| {
                        Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .xsmall()
                        .text_color(theme.muted_foreground)
                    })),
            )
            .children(icon.map(|icon| Icon::new(icon).xsmall().text_color(theme.muted_foreground)))
            .children(lamp)
            .child(
                div()
                    .flex_none()
                    .max_w(px(220.))
                    .truncate()
                    .text_color(label_color)
                    .child(row.label),
            )
            .when(row.prod, |el| {
                el.child(
                    div()
                        .px_1()
                        .rounded(windlass_ui::theme::RADIUS_SM)
                        .border_1()
                        .border_color(windlass_ui::theme::DANGER_SOFT_BORDER)
                        .bg(windlass_ui::theme::DANGER_SOFT_BG)
                        .text_color(windlass_ui::theme::DANGER_SOFT_TEXT)
                        .text_xs()
                        .child("prod"),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(row.detail),
            )
            .when_some(tooltip, |el, tip| {
                el.tooltip(move |window, cx| ui::text_tooltip(tip.clone(), window, cx))
            })
            .on_click(cx.listener(move |this, _, _, cx| this.click(&id, cx)))
    }
}

impl Render for Sidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, border, muted) = (theme.sidebar, theme.border, theme.muted_foreground);
        let rows: Vec<_> = self
            .rows()
            .into_iter()
            .enumerate()
            .map(|(ix, row)| self.render_row(ix, row, cx).into_any_element())
            .collect();
        let empty = rows.is_empty();
        ui::v_flex()
            .size_full()
            .bg(bg)
            .border_r_1()
            .border_color(border)
            .child(
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(muted)
                    .child("CONNECTIONS"),
            )
            .child(
                div()
                    .id("tree")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows)
                    .when(empty, |el| {
                        el.child(
                            div()
                                .px_3()
                                .text_sm()
                                .text_color(muted)
                                .child("No workspace. Open one with ⌘O."),
                        )
                    }),
            )
    }
}
