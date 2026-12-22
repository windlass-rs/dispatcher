//! Pure pieces of the app: the connection tree's model and its rows, the
//! statement under the cursor, results as a grid, and the words the views
//! show. No GPUI here, so all of it is unit-tested.

use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use quarry_core::{
    Engine, StatementKind,
    actions::{ConnectionSummary, ConnectionTestOutput, QueryRunOutput},
    schema::TableInfo,
    workspace::SavedQuery,
};
use windlass_core::action::{ActionError, ErrorCode};
use windlass_ui::grid::{GridColumn, GridData};

// ---------------------------------------------------------------- loading

/// Something read through an action, lazily.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Load<T> {
    #[default]
    NotLoaded,
    Loading,
    Loaded(T),
    Failed(String),
}

impl<T> Load<T> {
    pub fn loaded(&self) -> Option<&T> {
        match self {
            Load::Loaded(value) => Some(value),
            _ => None,
        }
    }

    pub fn is_idle(&self) -> bool {
        matches!(self, Load::NotLoaded | Load::Failed(_))
    }
}

// ---------------------------------------------------------------- tree

/// `connection.test`'s answer for a connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ConnStatus {
    #[default]
    Unknown,
    /// Through Capstan (`via`) and not tested: the window never connects
    /// one on its own, since that asks Capstan for a port forward (and
    /// Capstan may ask its user). Expanding it, or running a query on it,
    /// connects.
    NotConnected,
    Testing,
    Ok {
        version: String,
        elapsed_ms: u64,
    },
    /// What went wrong, in words for the user ([`error_text`]).
    Failed(String),
}

impl ConnStatus {
    pub fn from_test(out: &ConnectionTestOutput) -> Self {
        ConnStatus::Ok {
            version: out.server_version.clone(),
            elapsed_ms: out.elapsed_ms,
        }
    }

    /// The status in words, for the status bar (the tree shows only its
    /// dot): `sqlite 3.45 · connected in 2 ms`, the error, ...
    pub fn describe(&self) -> String {
        match self {
            ConnStatus::Unknown => "not tested".to_owned(),
            ConnStatus::NotConnected => "through a Capstan port forward, not connected: expand it \
                                         or run a query to connect (Capstan may ask first)"
                .to_owned(),
            ConnStatus::Testing => "connecting…".to_owned(),
            ConnStatus::Ok {
                version,
                elapsed_ms,
            } => format!("{version} · connected in {elapsed_ms} ms"),
            ConnStatus::Failed(error) => error.clone(),
        }
    }

    /// What a connection starts as: untested, and for one through Capstan
    /// not connected (nothing asks Capstan until the user does something).
    pub fn initial(summary: &ConnectionSummary) -> Self {
        if summary.via.is_some() {
            ConnStatus::NotConnected
        } else {
            ConnStatus::Testing
        }
    }
}

/// An action error in words for the user: Capstan's errors (a connection
/// through a Capstan forward; `details.mesh`, quarry-core's `capstan`)
/// say what happened and that a retry is possible; other errors keep
/// their message, after the code when it says something.
pub fn error_text(error: &ActionError) -> String {
    if let Some(text) = capstan_error_text(error) {
        return text;
    }
    match error.code {
        ErrorCode::Internal | ErrorCode::InvalidInput | ErrorCode::NotFound => {
            error.message.clone()
        }
        code => format!("{code}: {}", error.message),
    }
}

/// [`error_text`] for an error from Capstan, `None` for any other.
fn capstan_error_text(error: &ActionError) -> Option<String> {
    let mesh = error.details.as_ref()?.get("mesh")?;
    if mesh.get("app").and_then(|a| a.as_str()) != Some("capstan") {
        return None;
    }
    let text = match mesh.get("state").and_then(|s| s.as_str()) {
        Some("not_running") => {
            "Capstan isn't running. Open Capstan (or run `capstan daemon start`), then retry."
                .to_owned()
        }
        Some("unreachable") => {
            "Quarry can't reach Capstan. Check that it runs, then retry.".to_owned()
        }
        Some("denied") => "Capstan didn't allow the port forward. Retry to ask again.".to_owned(),
        _ => {
            let message = error
                .message
                .strip_prefix("Capstan: ")
                .unwrap_or(&error.message);
            format!("Capstan couldn't open the port forward: {message}. Retry")
        }
    };
    Some(text)
}

#[derive(Debug)]
pub struct ConnNode {
    pub summary: ConnectionSummary,
    pub expanded: bool,
    pub status: ConnStatus,
    pub tables: Load<Vec<TableNode>>,
}

#[derive(Debug)]
pub struct TableNode {
    pub info: TableInfo,
    pub expanded: bool,
}

#[derive(Debug)]
pub struct WorkspaceNode {
    pub root: PathBuf,
    /// The workspace's name, once `connection.list` said it.
    pub name: Option<String>,
    pub expanded: bool,
    pub connections: Load<Vec<ConnNode>>,
    pub queries_expanded: bool,
    pub queries: Load<Vec<SavedQuery>>,
}

impl WorkspaceNode {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            name: None,
            expanded: false,
            connections: Load::NotLoaded,
            queries_expanded: true,
            queries: Load::NotLoaded,
        }
    }

    pub fn label(&self) -> String {
        self.name.clone().unwrap_or_else(|| {
            self.root.file_name().map_or_else(
                || self.root.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        })
    }

    pub fn connection(&self, name: &str) -> Option<&ConnNode> {
        self.connections
            .loaded()?
            .iter()
            .find(|c| c.summary.name == name)
    }

    pub fn connection_mut(&mut self, name: &str) -> Option<&mut ConnNode> {
        match &mut self.connections {
            Load::Loaded(list) => list.iter_mut().find(|c| c.summary.name == name),
            _ => None,
        }
    }
}

/// Which node a row stands for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum NodeId {
    Workspace(PathBuf),
    Connection(PathBuf, String),
    /// `(workspace, connection, table index)`.
    Table(PathBuf, String, usize),
    Column(PathBuf, String, usize, usize),
    Index(PathBuf, String, usize, usize),
    Queries(PathBuf),
    Query(PathBuf, String),
    /// A loading or error line under its parent.
    Note(Box<NodeId>),
}

/// How a row is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Workspace,
    Connection,
    Table,
    View,
    Column,
    Index,
    Queries,
    Query,
    Loading,
    Error,
}

/// One visible row of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: NodeId,
    pub depth: usize,
    pub kind: RowKind,
    pub label: String,
    /// Muted text after the label (a column type, a status).
    pub detail: String,
    /// `Some(expanded)` when the row can expand.
    pub expanded: Option<bool>,
    /// The connection's status lamp, on connection rows.
    pub status: Option<ConnStatus>,
    /// A `prod` connection.
    pub prod: bool,
}

impl Row {
    fn new(id: NodeId, depth: usize, kind: RowKind, label: impl Into<String>) -> Self {
        Self {
            id,
            depth,
            kind,
            label: label.into(),
            detail: String::new(),
            expanded: None,
            status: None,
            prod: false,
        }
    }

    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    fn expandable(mut self, expanded: bool) -> Self {
        self.expanded = Some(expanded);
        self
    }
}

fn load_rows<T>(load: &Load<T>, parent: &NodeId, depth: usize, out: &mut Vec<Row>) -> bool {
    let note = NodeId::Note(Box::new(parent.clone()));
    match load {
        Load::NotLoaded | Load::Loading => {
            out.push(Row::new(note, depth, RowKind::Loading, "Loading…"));
            false
        }
        Load::Failed(error) => {
            out.push(Row::new(note, depth, RowKind::Error, error.clone()));
            false
        }
        Load::Loaded(_) => true,
    }
}

/// The visible rows, depth first.
pub fn rows(workspaces: &[WorkspaceNode]) -> Vec<Row> {
    let mut out = Vec::new();
    for ws in workspaces {
        let ws_id = NodeId::Workspace(ws.root.clone());
        out.push(
            Row::new(ws_id.clone(), 0, RowKind::Workspace, ws.label())
                .detail(ws.root.display().to_string())
                .expandable(ws.expanded),
        );
        if !ws.expanded {
            continue;
        }
        if load_rows(&ws.connections, &ws_id, 1, &mut out) {
            for conn in ws.connections.loaded().into_iter().flatten() {
                connection_rows(&ws.root, conn, &mut out);
            }
        }
        let queries_id = NodeId::Queries(ws.root.clone());
        let count = ws
            .queries
            .loaded()
            .map(|q| q.len().to_string())
            .unwrap_or_default();
        out.push(
            Row::new(queries_id.clone(), 1, RowKind::Queries, "Saved queries")
                .detail(count)
                .expandable(ws.queries_expanded),
        );
        if ws.queries_expanded && load_rows(&ws.queries, &queries_id, 2, &mut out) {
            for query in ws.queries.loaded().into_iter().flatten() {
                out.push(
                    Row::new(
                        NodeId::Query(ws.root.clone(), query.name.clone()),
                        2,
                        RowKind::Query,
                        query.name.clone(),
                    )
                    .detail(query.description.clone().unwrap_or_default()),
                );
            }
        }
    }
    out
}

fn connection_rows(root: &Path, conn: &ConnNode, out: &mut Vec<Row>) {
    let name = &conn.summary.name;
    let id = NodeId::Connection(root.to_path_buf(), name.clone());
    let mut detail = connection_detail(&conn.summary);
    if conn.summary.via.is_some() {
        detail.push_str(match conn.status {
            ConnStatus::Testing => " · through Capstan · connecting…",
            ConnStatus::Ok { .. } => " · through Capstan",
            _ => " · through Capstan · not connected",
        });
    }
    let mut row = Row::new(id.clone(), 1, RowKind::Connection, name.clone())
        .detail(detail)
        .expandable(conn.expanded);
    row.status = Some(conn.status.clone());
    row.prod = conn.summary.prod;
    out.push(row);
    if !conn.expanded {
        return;
    }
    if !load_rows(&conn.tables, &id, 2, out) {
        // A failed load (a denied forward, a server down): clicking the
        // line tries again.
        if let (Load::Failed(_), Some(note)) = (&conn.tables, out.last_mut()) {
            note.detail = "Click to retry".to_owned();
        }
        return;
    }
    for (t, table) in conn.tables.loaded().into_iter().flatten().enumerate() {
        let kind = if table.info.kind == "view" {
            RowKind::View
        } else {
            RowKind::Table
        };
        let label = match &table.info.schema {
            Some(schema) if schema != "public" => format!("{schema}.{}", table.info.name),
            _ => table.info.name.clone(),
        };
        out.push(
            Row::new(
                NodeId::Table(root.to_path_buf(), name.clone(), t),
                2,
                kind,
                label,
            )
            .detail(format!("{} columns", table.info.columns.len()))
            .expandable(table.expanded),
        );
        if !table.expanded {
            continue;
        }
        for (c, column) in table.info.columns.iter().enumerate() {
            let mut detail = column.data_type.to_lowercase();
            if column.primary_key {
                detail.push_str(" · pk");
            }
            if !column.nullable {
                detail.push_str(" · not null");
            }
            out.push(
                Row::new(
                    NodeId::Column(root.to_path_buf(), name.clone(), t, c),
                    3,
                    RowKind::Column,
                    column.name.clone(),
                )
                .detail(detail),
            );
        }
        for (i, index) in table.info.indexes.iter().enumerate() {
            let mut detail = index.columns.join(", ");
            if index.unique {
                detail.push_str(" · unique");
            }
            out.push(
                Row::new(
                    NodeId::Index(root.to_path_buf(), name.clone(), t, i),
                    3,
                    RowKind::Index,
                    index.name.clone(),
                )
                .detail(detail),
            );
        }
    }
}

/// `sqlite · app.db`, `postgres · app@db.local:5432/app`.
pub fn connection_detail(c: &ConnectionSummary) -> String {
    let target = match (&c.path, &c.host) {
        (Some(path), _) => path.clone(),
        (None, Some(host)) => {
            let user = c
                .user
                .as_deref()
                .map(|u| format!("{u}@"))
                .unwrap_or_default();
            let port = c.port.map(|p| format!(":{p}")).unwrap_or_default();
            let db = c
                .database
                .as_deref()
                .map(|d| format!("/{d}"))
                .unwrap_or_default();
            format!("{user}{host}{port}{db}")
        }
        (None, None) => String::new(),
    };
    if target.is_empty() {
        c.engine.as_str().to_owned()
    } else {
        format!("{} · {target}", c.engine.as_str())
    }
}

// ---------------------------------------------------------------- statements

/// The byte ranges of the statements in `sql`, split on `;` outside
/// quotes and comments, trimmed; empty statements are left out.
pub fn statement_ranges(sql: &str) -> Vec<Range<usize>> {
    #[derive(Clone, Copy, PartialEq)]
    enum State {
        Code,
        Single,
        Double,
        Backtick,
        LineComment,
        BlockComment,
    }
    let bytes = sql.as_bytes();
    let mut ranges = Vec::new();
    let mut state = State::Code;
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        match state {
            State::Code => match b {
                b'\'' => state = State::Single,
                b'"' => state = State::Double,
                b'`' => state = State::Backtick,
                b'-' if next == Some(b'-') => state = State::LineComment,
                b'/' if next == Some(b'*') => {
                    state = State::BlockComment;
                    i += 1;
                }
                b';' => {
                    push_trimmed(sql, start..i, &mut ranges);
                    start = i + 1;
                }
                _ => {}
            },
            // A doubled quote is an escaped one; it closes and reopens.
            State::Single if b == b'\'' => state = State::Code,
            State::Double if b == b'"' => state = State::Code,
            State::Backtick if b == b'`' => state = State::Code,
            State::LineComment if b == b'\n' => state = State::Code,
            State::BlockComment if b == b'*' && next == Some(b'/') => {
                state = State::Code;
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    push_trimmed(sql, start..sql.len(), &mut ranges);
    ranges
}

fn push_trimmed(sql: &str, range: Range<usize>, out: &mut Vec<Range<usize>>) {
    let text = &sql[range.clone()];
    let lead = text.len() - text.trim_start().len();
    let trimmed = text.trim();
    if trimmed.is_empty() || is_only_comments(trimmed) {
        return;
    }
    let begin = range.start + lead;
    out.push(begin..begin + trimmed.len());
}

/// Whether `text` holds nothing but `--` and `/* */` comments.
fn is_only_comments(text: &str) -> bool {
    let mut rest = text.trim_start();
    loop {
        if rest.is_empty() {
            return true;
        }
        if let Some(after) = rest.strip_prefix("--") {
            rest = after.split_once('\n').map_or("", |(_, r)| r).trim_start();
        } else if let Some(after) = rest.strip_prefix("/*") {
            rest = after.split_once("*/").map_or("", |(_, r)| r).trim_start();
        } else {
            return false;
        }
    }
}

/// What Cmd-Enter runs: the selection if there is one, else the statement
/// the cursor is in (or the one just before it, when the cursor sits after
/// its `;`), else the whole text.
pub fn statement_at(sql: &str, cursor: usize, selection: Range<usize>) -> String {
    if selection.start < selection.end
        && let Some(selected) = sql.get(selection.clone())
        && !selected.trim().is_empty()
    {
        return selected.trim().to_owned();
    }
    let ranges = statement_ranges(sql);
    let found = ranges
        .iter()
        .find(|r| r.start <= cursor && cursor <= r.end)
        .or_else(|| ranges.iter().rev().find(|r| r.end <= cursor))
        .or_else(|| ranges.first());
    found
        .and_then(|r| sql.get(r.clone()))
        .unwrap_or(sql)
        .trim()
        .to_owned()
}

// ---------------------------------------------------------------- words

/// What the editor says before running: `read · 1 statement`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub kind: StatementKind,
    pub statements: usize,
    /// Dangerous functions the SQL calls.
    pub functions: Vec<String>,
    pub parse_error: Option<String>,
}

impl Preview {
    pub fn of(engine: Engine, sql: &str) -> Option<Self> {
        if sql.trim().is_empty() {
            return None;
        }
        let c = quarry_core::classify(engine, sql);
        Some(Self {
            kind: c.kind,
            statements: c.statements,
            functions: c.functions,
            parse_error: c.parse_error,
        })
    }

    pub fn label(&self) -> String {
        let mut text = self.kind.as_str().to_owned();
        match self.statements {
            0 => {}
            1 => text.push_str(" · 1 statement"),
            n => text.push_str(&format!(" · {n} statements")),
        }
        if !self.functions.is_empty() {
            text.push_str(&format!(" · calls {}", self.functions.join(", ")));
        }
        text
    }

    /// Whether running it changes something (or might).
    pub fn writes(&self) -> bool {
        !self.kind.is_read()
    }
}

/// `3 rows · 12 ms`, `2 rows affected · 4 ms`, with the limit notice.
pub fn run_summary(out: &QueryRunOutput) -> String {
    let mut parts = vec![out.kind.as_str().to_owned()];
    if !out.result_sets.is_empty() || out.rows_affected == 0 {
        parts.push(plural(out.row_count, "row"));
    }
    if out.rows_affected > 0 {
        parts.push(format!("{} affected", plural(out.rows_affected, "row")));
    }
    if out.statements > 1 {
        parts.push(plural(
            u64::try_from(out.statements).unwrap_or(u64::MAX),
            "statement",
        ));
    }
    parts.push(format!("{} ms", out.elapsed_ms));
    if out.read_only {
        parts.push("read-only".to_owned());
    }
    parts.join(" · ")
}

pub fn plural(n: u64, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// A result column's type as its header shows it: lowercase, and `—` when
/// the database doesn't know it (SQLite says `NULL`, or nothing, for a
/// computed column).
pub fn column_type(data_type: &str) -> String {
    let t = data_type.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("null") {
        "—".to_owned()
    } else {
        t.to_lowercase()
    }
}

/// The grid of one result set.
pub fn grid_of(out: &QueryRunOutput, set: usize) -> GridData {
    match out.result_sets.get(set) {
        Some(rs) => GridData::new(
            rs.columns
                .iter()
                .map(|c| GridColumn::new(c.name.clone(), Some(column_type(&c.data_type))))
                .collect(),
            rs.rows.clone(),
        ),
        None => GridData::default(),
    }
}

#[cfg(test)]
mod tests {
    use quarry_core::engine::{ResultColumn, ResultSet};
    use serde_json::json;

    use super::*;

    fn ranges(sql: &str) -> Vec<&str> {
        statement_ranges(sql).into_iter().map(|r| &sql[r]).collect()
    }

    #[test]
    fn splits_statements_outside_quotes_and_comments() {
        assert_eq!(ranges("select 1; select 2"), ["select 1", "select 2"]);
        assert_eq!(
            ranges("select ';' as a;\n-- a; comment\nselect \"x;y\";"),
            ["select ';' as a", "-- a; comment\nselect \"x;y\""]
        );
        assert_eq!(ranges("/* a; b */ select 1;;  ;"), ["/* a; b */ select 1"]);
        assert_eq!(ranges("select 'it''s; ok'"), ["select 'it''s; ok'"]);
        assert_eq!(ranges("select 1; -- trailing"), ["select 1"]);
        assert!(ranges("  ").is_empty());
    }

    #[test]
    fn runs_the_selection_or_the_statement_at_the_cursor() {
        let sql = "select 1;\nselect 2;\n\nselect 3";
        assert_eq!(statement_at(sql, 0, 0..0), "select 1");
        assert_eq!(statement_at(sql, 12, 12..12), "select 2");
        // Just after `select 2;`: still that one.
        assert_eq!(statement_at(sql, 19, 19..19), "select 2");
        assert_eq!(statement_at(sql, sql.len(), 0..0), "select 3");
        assert_eq!(statement_at(sql, 0, 10..18), "select 2");
        assert_eq!(statement_at("", 0, 0..0), "");
    }

    #[test]
    fn previews_name_the_kind() {
        let p = Preview::of(Engine::Sqlite, "select 1").unwrap_or_else(|| unreachable!());
        assert_eq!(p.label(), "read · 1 statement");
        assert!(!p.writes());
        let p = Preview::of(Engine::Sqlite, "insert into t values (1); delete from t")
            .unwrap_or_else(|| unreachable!());
        assert_eq!(p.label(), "write · 2 statements");
        assert!(p.writes());
        assert_eq!(Preview::of(Engine::Sqlite, "  "), None);
    }

    fn output(rows_affected: u64, sets: usize) -> QueryRunOutput {
        QueryRunOutput {
            connection: "local".into(),
            kind: if sets > 0 {
                StatementKind::Read
            } else {
                StatementKind::Write
            },
            statements: 1,
            read_only: sets > 0,
            result_sets: (0..sets)
                .map(|_| ResultSet {
                    columns: vec![ResultColumn {
                        name: "id".into(),
                        data_type: "INTEGER".into(),
                    }],
                    rows: vec![vec![json!(1)], vec![json!(2)]],
                })
                .collect(),
            rows_affected,
            row_count: if sets > 0 { 2 } else { 0 },
            truncated: false,
            elapsed_ms: 3,
        }
    }

    #[test]
    fn summaries_and_grids() {
        assert_eq!(
            run_summary(&output(0, 1)),
            "read · 2 rows · 3 ms · read-only"
        );
        assert_eq!(run_summary(&output(1, 0)), "write · 1 row affected · 3 ms");
        let grid = grid_of(&output(0, 1), 0);
        assert_eq!(grid.columns[0].detail.as_deref(), Some("integer"));
        assert_eq!(column_type("NULL"), "—");
        assert_eq!(column_type(""), "—");
        assert_eq!(column_type("int4"), "int4");
        assert_eq!(grid.rows.len(), 2);
        assert_eq!(grid_of(&output(0, 1), 3), GridData::default());
    }

    fn summary(name: &str) -> ConnectionSummary {
        ConnectionSummary {
            name: name.into(),
            engine: Engine::Sqlite,
            host: None,
            port: None,
            database: None,
            user: None,
            path: Some("app.db".into()),
            tags: vec![],
            prod: false,
            password_stored: false,
            neon: None,
            neon_api_key_stored: false,
            via: None,
        }
    }

    #[test]
    fn capstan_errors_read_as_words() {
        let capstan = |code: ErrorCode, state: &str, message: &str| {
            ActionError::new(code, message)
                .with_details(json!({ "mesh": { "app": "capstan", "state": state } }))
        };
        assert_eq!(
            error_text(&capstan(
                ErrorCode::Denied,
                "denied",
                "Capstan: the user denied port.forward"
            )),
            "Capstan didn't allow the port forward. Retry to ask again."
        );
        assert!(
            error_text(&capstan(ErrorCode::Failed, "not_running", "needs Capstan"))
                .starts_with("Capstan isn't running.")
        );
        assert_eq!(
            error_text(&capstan(
                ErrorCode::NotFound,
                "failed",
                "Capstan: no Service shop/postgres"
            )),
            "Capstan couldn't open the port forward: no Service shop/postgres. Retry"
        );
        // Anything else keeps its message (and a telling code).
        assert_eq!(
            error_text(&ActionError::new(
                ErrorCode::Denied,
                "the user denied query.run"
            )),
            "denied: the user denied query.run"
        );
        assert_eq!(
            error_text(&ActionError::new(ErrorCode::NotFound, "no table")),
            "no table"
        );
    }

    #[test]
    fn a_connection_through_capstan_starts_not_connected() {
        let mut via = summary("k8s");
        via.path = None;
        via.engine = Engine::Postgres;
        via.via = Some("capstan://kind-dev/shop/service/postgres:5432".into());
        assert_eq!(ConnStatus::initial(&via), ConnStatus::NotConnected);
        assert_eq!(ConnStatus::initial(&summary("local")), ConnStatus::Testing);
        let root = PathBuf::from("/w");
        let mut ws = WorkspaceNode::new(root.clone());
        ws.expanded = true;
        ws.queries = Load::Loaded(vec![]);
        ws.connections = Load::Loaded(vec![ConnNode {
            summary: via,
            expanded: true,
            status: ConnStatus::Failed("Capstan didn't allow the port forward.".into()),
            tables: Load::Failed("Capstan didn't allow the port forward.".into()),
        }]);
        let all = rows(std::slice::from_ref(&ws));
        assert_eq!(all[1].detail, "postgres · through Capstan · not connected");
        assert_eq!(all[2].kind, RowKind::Error);
        assert_eq!(all[2].detail, "Click to retry");
    }

    #[test]
    fn tree_rows_follow_expansion_and_loading() {
        let root = PathBuf::from("/w");
        let mut ws = WorkspaceNode::new(root.clone());
        let collapsed = rows(std::slice::from_ref(&ws));
        assert_eq!(collapsed.len(), 1);
        assert_eq!(collapsed[0].label, "w");
        ws.expanded = true;
        ws.connections = Load::Loading;
        let loading = rows(std::slice::from_ref(&ws));
        assert_eq!(loading[1].kind, RowKind::Loading);
        ws.name = Some("demo".into());
        ws.connections = Load::Loaded(vec![ConnNode {
            summary: summary("local"),
            expanded: true,
            status: ConnStatus::Ok {
                version: "3.45".into(),
                elapsed_ms: 1,
            },
            tables: Load::Loaded(vec![TableNode {
                info: TableInfo {
                    schema: None,
                    name: "users".into(),
                    kind: "table".into(),
                    columns: vec![quarry_core::schema::ColumnInfo {
                        name: "id".into(),
                        data_type: "INTEGER".into(),
                        nullable: false,
                        default: None,
                        primary_key: true,
                    }],
                    indexes: vec![],
                    foreign_keys: vec![],
                },
                expanded: true,
            }]),
        }]);
        ws.queries = Load::Failed("no queries/".into());
        let all = rows(std::slice::from_ref(&ws));
        let labels: Vec<(usize, &str, &str)> = all
            .iter()
            .map(|r| (r.depth, r.label.as_str(), r.detail.as_str()))
            .collect();
        assert_eq!(
            labels,
            [
                (0, "demo", "/w"),
                (1, "local", "sqlite · app.db"),
                (2, "users", "1 columns"),
                (3, "id", "integer · pk · not null"),
                (1, "Saved queries", ""),
                (2, "no queries/", ""),
            ]
        );
        assert!(ws.connection("local").is_some());
    }
}
