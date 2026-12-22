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
    AnyElement, Context, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, StatefulInteractiveElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use quarry_core::{
    Engine,
    actions::{ConnectionListOutput, ConnectionTestOutput, QueryListOutput, SchemaDescribeOutput},
};
use serde_json::json;
use windlass_ui::{
    button::secondary_button,
    caption::{caption, section_label},
    chip::{Tone, count, prod_chip, status_dot, tag},
    empty::EmptyState,
    settings::short_path,
    theme::{self, TextScale as _},
};

use crate::{
    actions::OpenWorkspace,
    api::{Api, root_arg},
    model::{self, ConnNode, ConnStatus, Load, NodeId, Row, RowKind, TableNode, WorkspaceNode},
    ui::{self, Icon, IconName, Sizable as _},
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
    /// The row under the mouse ([`Sidebar::hover_note`]).
    hovered: Option<NodeId>,
    tasks: Vec<Task<()>>,
}

impl EventEmitter<SidebarEvent> for Sidebar {}

impl Sidebar {
    pub fn new(api: Api) -> Self {
        Self {
            api,
            workspaces: Vec::new(),
            selected: None,
            hovered: None,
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

    /// What the status bar says about the row under the mouse: a
    /// workspace's full path, a connection's status, a failure. Rows have
    /// no tooltips: one would cover the rows under it.
    pub fn hover_note(&self) -> Option<String> {
        let id = self.hovered.as_ref()?;
        let row = self.rows().into_iter().find(|r| &r.id == id)?;
        match (&row.kind, &row.id) {
            (RowKind::Workspace, NodeId::Workspace(root)) => Some(root.display().to_string()),
            (RowKind::Connection, _) => Some(format!(
                "{} · {}",
                row.label,
                row.status
                    .as_ref()
                    .map(ConnStatus::describe)
                    .unwrap_or_default()
            )),
            (RowKind::Error, _) => Some(row.label),
            (RowKind::Query, _) if !row.detail.is_empty() => {
                Some(format!("{} · {}", row.label, row.detail))
            }
            _ => None,
        }
    }

    fn set_hovered(&mut self, id: &NodeId, hovered: bool, cx: &mut Context<Self>) {
        if hovered {
            self.hovered = Some(id.clone());
        } else if self.hovered.as_ref() == Some(id) {
            self.hovered = None;
        } else {
            return;
        }
        cx.notify();
    }

    fn render_row(&self, ix: usize, row: Row, cx: &mut Context<Self>) -> AnyElement {
        if row.kind == RowKind::Error {
            return self.render_error_row(ix, row, cx);
        }
        let selected = self.selected.as_ref() == Some(&row.id);
        let id = row.id.clone();
        let hover_id = row.id.clone();
        let chevron = div()
            .w(px(12.))
            .flex_none()
            .children(row.expanded.map(|open| {
                Icon::new(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .xsmall()
                .text_color(theme::TEXT_3)
            }));
        let icon = |name: IconName| {
            Icon::new(name)
                .small()
                .text_color(theme::TEXT_3)
                .into_any_element()
        };
        let lead: Option<AnyElement> = match row.kind {
            RowKind::Workspace => Some(icon(if row.expanded == Some(true) {
                IconName::FolderOpen
            } else {
                IconName::Folder
            })),
            RowKind::Connection => row
                .status
                .as_ref()
                .map(|status| status_dot(status_tone(status)).into_any_element()),
            RowKind::Table | RowKind::View => Some(icon(IconName::LayoutDashboard)),
            RowKind::Queries => Some(icon(IconName::Folder)),
            RowKind::Query => Some(icon(IconName::FileText)),
            RowKind::Index => Some(tag("idx").into_any_element()),
            _ => None,
        };
        // Cut labels show their whole text on hover.
        let label = ui::truncated("label", row.label.clone())
            .flex_shrink(1.)
            .max_w(px(200.));
        let label = match row.kind {
            RowKind::Workspace => label
                .font_weight(theme::WEIGHT_MEDIUM)
                .text_color(theme::TEXT),
            RowKind::Column | RowKind::Index => label.text_mono().text_color(theme::TEXT_2),
            RowKind::Loading => label.text_color(theme::TEXT_3),
            _ => label.text_color(theme::TEXT),
        };
        let detail = match row.kind {
            RowKind::Workspace => match &row.id {
                NodeId::Workspace(root) => short_path(root, home_dir().as_deref()),
                _ => row.detail.clone(),
            },
            _ => row.detail.clone(),
        };
        // Counts sit on the right; descriptions follow the label.
        let right_aligned = matches!(row.kind, RowKind::Table | RowKind::View | RowKind::Queries);
        let detail_el = if right_aligned {
            div()
                .flex_1()
                .child(div().flex().justify_end().child(caption(detail)))
        } else {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .text_caption()
                .child(ui::truncated("detail", detail).flex_1())
        };
        ui::h_flex()
            .id(("tree-row", ix))
            .h(px(28.))
            .flex_none()
            .pl(px(8. + 14. * row.depth as f32))
            .pr(theme::SPACE_8)
            .gap(theme::SPACE_6)
            .rounded(theme::RADIUS_SM)
            .cursor_pointer()
            .map(|el| {
                if selected {
                    el.bg(theme::RAISED)
                } else {
                    el.hover(|s| s.bg(theme::HOVER))
                }
            })
            .child(chevron)
            .children(lead)
            .child(label)
            .when(row.prod, |el| el.child(prod_chip()))
            .child(detail_el)
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                this.set_hovered(&hover_id, *hovered, cx)
            }))
            .on_click(cx.listener(move |this, _, _, cx| this.click(&id, cx)))
            .into_any_element()
    }

    /// A load that failed (a denied forward, a server down): the error in
    /// words and Retry, which loads it again.
    fn render_error_row(&self, ix: usize, row: Row, cx: &mut Context<Self>) -> AnyElement {
        let id = row.id.clone();
        let hover_id = row.id.clone();
        ui::v_flex()
            .id(("tree-error", ix))
            .flex_none()
            .ml(px(8. + 14. * row.depth as f32 + 18.))
            .mr(theme::SPACE_8)
            .my(theme::SPACE_4)
            .p(theme::SPACE_10)
            .gap(theme::SPACE_8)
            .rounded(theme::RADIUS)
            .border_1()
            .border_color(theme::DANGER_SOFT_BORDER)
            .bg(theme::DANGER_SOFT_BG)
            .child(
                ui::h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(theme::SPACE_6)
                    .items_start()
                    .child(
                        Icon::new(IconName::CircleAlert)
                            .small()
                            .text_color(theme::DANGER),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_mono()
                            .text_color(theme::DANGER_SOFT_TEXT)
                            .child(row.label),
                    ),
            )
            .child(
                ui::h_flex().child(
                    secondary_button(("tree-retry", ix), "Retry")
                        .on_click(cx.listener(move |this, _, _, cx| this.click(&id, cx))),
                ),
            )
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                this.set_hovered(&hover_id, *hovered, cx)
            }))
            .into_any_element()
    }
}

/// A connection's dot: green connected, red failed, gray otherwise (not
/// tested, connecting, or through Capstan and not connected yet).
fn status_tone(status: &ConnStatus) -> Tone {
    match status {
        ConnStatus::Ok { .. } => Tone::Success,
        ConnStatus::Failed(_) => Tone::Danger,
        ConnStatus::Testing | ConnStatus::Unknown | ConnStatus::NotConnected => Tone::Neutral,
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

impl Render for Sidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<_> = self
            .rows()
            .into_iter()
            .enumerate()
            .map(|(ix, row)| self.render_row(ix, row, cx))
            .collect();
        let connections: usize = self
            .workspaces
            .iter()
            .filter_map(|w| w.connections.loaded())
            .map(Vec::len)
            .sum();
        let body = if rows.is_empty() {
            EmptyState::new("No workspace open")
                .icon(IconName::FolderOpen)
                .detail("A folder with connections/ and queries/")
                .action("Open Workspace…", |window, cx| {
                    window.dispatch_action(Box::new(OpenWorkspace), cx)
                })
                .into_any_element()
        } else {
            div()
                .id("tree")
                .size_full()
                .overflow_y_scroll()
                .px(theme::SPACE_6)
                .pb(theme::SPACE_12)
                .flex()
                .flex_col()
                .gap(px(1.))
                .children(rows)
                .into_any_element()
        };
        ui::v_flex()
            .size_full()
            .bg(theme::BG)
            .text_body()
            .child(
                ui::h_flex()
                    .flex_none()
                    .px(theme::SPACE_16)
                    .pt(theme::SPACE_16)
                    .pb(theme::SPACE_8)
                    .child(section_label("Connections"))
                    .child(div().flex_1())
                    .when(connections > 0, |el| {
                        el.child(count(connections.to_string(), false))
                    }),
            )
            .child(div().flex_1().min_h_0().child(body))
    }
}
