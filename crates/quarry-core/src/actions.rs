//! Quarry's actions, registered on the kernel's registry: the same path for
//! people (CLI, later the app), coding agents and MCP clients.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::FutureExt;
use futures::future::BoxFuture;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use windlass_core::action::{
    Action, ActionContext, ActionError, ErrorCode, SideEffect, TargetCheck,
};
use windlass_core::known_roots::AddRootError;
use windlass_core::secrets::{Secret, SecretStore};

use crate::classify::{self, StatementKind, classify};
use crate::engine::{self, Capabilities, Db, EngineError, Limits, Plan, ResultSet, elapsed_ms};
use crate::known::{KnownWorkspace, KnownWorkspaces};
use crate::policy::{self, DbTarget};
use crate::schema::{self, TableInfo};
use crate::state::WorkspaceHandle;
use crate::trust::ConnectionTrust;
use crate::workspace::{
    Connection, ConnectionFile, Engine, MAX_ROW_LIMIT, NeonConfig, SavedQuery, Workspace,
    WorkspaceError,
};

pub use crate::branches::{
    BranchCreate, BranchCreateInput, BranchCreateOutput, BranchDelete, BranchEntry, BranchInput,
    BranchList, BranchListInput, BranchListOutput, BranchOutput, BranchReset, ConnectionUseBranch,
    UseBranchOutput,
};

pub(crate) fn workspace_error(e: WorkspaceError) -> ActionError {
    match e {
        WorkspaceError::NotFound(_)
        | WorkspaceError::NoneGiven
        | WorkspaceError::NoConnection(_)
        | WorkspaceError::NoQuery(_) => ActionError::not_found(e.to_string()),
        WorkspaceError::InvalidName(_)
        | WorkspaceError::NotAbsolute(_)
        | WorkspaceError::Parse { .. } => ActionError::invalid_input(e.to_string()),
        WorkspaceError::Exists(_)
        | WorkspaceError::ConnectionExists(_)
        | WorkspaceError::QueryExists(_) => ActionError::new(ErrorCode::Conflict, e.to_string()),
        WorkspaceError::Read { .. } | WorkspaceError::Write { .. } => {
            ActionError::failed(e.to_string())
        }
    }
}

fn engine_error(e: EngineError) -> ActionError {
    match e {
        EngineError::Config { .. } => ActionError::invalid_input(e.to_string()),
        EngineError::Connect { .. } => ActionError::transport(e.to_string()),
        EngineError::Database(_) => ActionError::failed(e.to_string()),
        EngineError::Timeout(ms) => {
            ActionError::failed(e.to_string()).with_details(serde_json::json!({ "timeout_ms": ms }))
        }
    }
}

/// The call's workspace: the one its input names, else the connection's
/// client root, else the registry's default ([`WorkspaceHandle`]). For agents and MCP clients it must be
/// [known](crate::known) (id and location), whatever the policy saw: the
/// workspace may have appeared or changed since.
pub(crate) fn open(cx: &ActionContext, named: Option<&str>) -> Result<Workspace, ActionError> {
    let workspace = cx
        .service::<WorkspaceHandle>()?
        .open_in(named, cx.client_root())
        .map_err(workspace_error)?;
    if !cx.caller().acts_for_user() {
        cx.service::<KnownWorkspaces>()?
            .check(&workspace)
            .map_err(ActionError::denied)?;
    }
    Ok(workspace)
}

/// The secret store as this call sees it: `QUARRY_SECRET_*` variables the
/// client forwarded (through a daemon) win over the daemon's own.
pub(crate) fn store(cx: &ActionContext) -> Result<Arc<dyn SecretStore>, ActionError> {
    cx.secret_store()
}

/// The password of `connection`, if one is stored and its engine uses one
/// (SQLite doesn't).
fn password(
    cx: &ActionContext,
    workspace: &Workspace,
    connection: &Connection,
) -> Result<Option<Secret>, ActionError> {
    if !connection.file.engine.driver().needs_password() {
        return Ok(None);
    }
    let password = store(cx)?
        .get(&workspace.password_key(&connection.name))
        .map_err(|e| ActionError::failed(e.to_string()))?;
    if password.is_some() {
        // Only to the server the user stored it for (`crate::trust`).
        cx.service::<ConnectionTrust>()?
            .check_secret(cx.caller(), workspace, connection)?;
    }
    Ok(password)
}

/// The connection `name` of `workspace` as calls see it: its file, plus the
/// `prod` tags the user pinned ([`crate::trust`]). A call from the user's
/// own client records it first (migration) and pins `prod` tags the file
/// has gained.
pub(crate) fn connection_for(
    cx: &ActionContext,
    workspace: &Workspace,
    name: &str,
) -> Result<Connection, ActionError> {
    let connection = workspace.connection(name).map_err(workspace_error)?;
    let trust = cx.service::<ConnectionTrust>()?;
    trust.note(cx.caller(), workspace, &connection);
    Ok(trust.apply(workspace, connection))
}

fn changed() -> ActionError {
    ActionError::new(
        ErrorCode::Conflict,
        "the connection or saved query changed after the call was approved; retry",
    )
}

/// Refuses to run anything other than what the policy decided on (and a
/// person may have approved): a saved query or connection file edited
/// while the approval was pending is a conflict. Returns the target the
/// policy decided on, if it decided on one (agents' calls).
fn check_target(
    cx: &ActionContext,
    workspace: &Workspace,
    input: &Value,
) -> Result<Option<DbTarget>, ActionError> {
    let approved = match cx.policy_check() {
        TargetCheck::NotApplicable => return Ok(None),
        TargetCheck::Unresolved => None,
        TargetCheck::Resolved(_) => Some(cx.approved_target::<DbTarget>().ok_or_else(|| {
            ActionError::internal("the approved target is not a Quarry database target")
        })?),
    };
    let trust = cx.service::<ConnectionTrust>()?;
    let now = policy::resolve(workspace, &trust, cx.action().as_str(), input)
        .ok()
        .flatten();
    if now.is_some() && now.as_ref() != approved {
        return Err(changed());
    }
    Ok(approved.cloned())
}

/// The SQL a `query.run` or `query.explain` runs, read once.
///
/// When the policy decided on a target (an agent's call), exactly its SQL,
/// whose digest must match: never a second read of a saved query, which a
/// racing `query.save` (or anyone editing the file) could have replaced
/// with a statement nobody approved. When the policy found nothing to run
/// (`Unresolved`), whatever appeared since is a conflict, never run. The
/// user's own calls read the input's SQL now.
fn sql_to_run(
    cx: &ActionContext,
    workspace: &Workspace,
    input: &Value,
    approved: Option<DbTarget>,
) -> Result<String, ActionError> {
    match cx.policy_check() {
        TargetCheck::NotApplicable => {
            policy::sql_of(workspace, input).map_err(ActionError::invalid_input)
        }
        TargetCheck::Unresolved => match policy::resolve(
            workspace,
            &*cx.service::<ConnectionTrust>()?,
            cx.action().as_str(),
            input,
        ) {
            Ok(Some(_)) => Err(changed()),
            Ok(None) => Err(ActionError::internal("query actions resolve a target")),
            Err(e) => Err(ActionError::invalid_input(e)),
        },
        TargetCheck::Resolved(_) => {
            let approved = approved.ok_or_else(|| {
                ActionError::internal("the approved target is not a Quarry database target")
            })?;
            match (approved.sql, approved.sql_sha256) {
                (Some(sql), Some(digest)) if policy::sql_sha256(&sql) == digest => Ok(sql),
                (Some(_), Some(_)) => Err(changed()),
                _ => Err(ActionError::internal("the approved target holds no SQL")),
            }
        }
    }
}

/// A test hook: when the registry holds one, the actions that check their
/// target call it right after the check, before reading anything else.
/// Tests use it to change files in the window a racing writer would use
/// (a `query.save` landing between the check and the run).
#[doc(hidden)]
#[derive(Clone)]
pub struct AfterTargetCheck(pub Arc<dyn Fn() + Send + Sync>);

impl std::fmt::Debug for AfterTargetCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AfterTargetCheck")
    }
}

fn after_target_check(cx: &ActionContext) {
    if let Ok(hook) = cx.service::<AfterTargetCheck>() {
        (hook.0)();
    }
}

fn limits(workspace: &Workspace, limit: Option<u32>, timeout_ms: Option<u64>) -> Limits {
    let defaults = workspace.manifest().defaults;
    Limits {
        row_limit: limit.unwrap_or(defaults.row_limit).min(MAX_ROW_LIMIT),
        timeout: Duration::from_millis(timeout_ms.unwrap_or(defaults.timeout_ms).max(1)),
    }
}

async fn connect(
    cx: &ActionContext,
    workspace: &Workspace,
    connection: &Connection,
    read_only: bool,
    limits: Limits,
) -> Result<Db, ActionError> {
    let password = password(cx, workspace, connection)?;
    // Agents' writes are sandboxed like reads (DuckDB: no files, URLs or
    // extensions outside the database).
    let sandboxed = read_only || cx.caller().is_agent();
    let server = through_capstan(cx, connection).await?;
    engine::connect_sandboxed(
        workspace,
        server.as_ref().unwrap_or(connection),
        password.as_ref(),
        read_only,
        sandboxed,
        limits,
    )
    .await
    .map_err(engine_error)
}

/// For a connection through Capstan (`via`): the same connection pointed
/// at a forward to its service, from Capstan ([`crate::capstan`]). The
/// password and the policy stay the original connection's: bound to the
/// service, not to the forward's local port.
async fn through_capstan(
    cx: &ActionContext,
    connection: &Connection,
) -> Result<Option<Connection>, ActionError> {
    let Some(via) = &connection.via else {
        return Ok(None);
    };
    let name = &connection.name;
    let file = &connection.file;
    if !matches!(file.engine, Engine::Postgres | Engine::Mysql) {
        return Err(ActionError::invalid_input(format!(
            "connections/{name}.toml: `via` is for Postgres and MySQL connections"
        )));
    }
    if file.host.is_some() || file.port.is_some() {
        return Err(ActionError::invalid_input(format!(
            "connections/{name}.toml: the server is `via`'s service; leave out `host` and `port`"
        )));
    }
    let trust = cx.service::<ConnectionTrust>()?;
    let capstan = trust.capstan().ok_or_else(|| {
        ActionError::unsupported(format!(
            "connection {name:?} goes through Capstan ({}), and this Quarry can't reach Capstan",
            via.identity()
        ))
    })?;
    let forward = capstan
        .forward(name, via, cx.caller().acts_for_user())
        .await?;
    let mut server = connection.clone();
    server.via = None;
    server.file.host = Some(forward.address.ip().to_string());
    server.file.port = Some(forward.address.port());
    Ok(Some(server))
}

// ---------------------------------------------------------------- connection.list

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionListInput {
    /// The workspace: the absolute path of the directory holding
    /// quarry.toml. Default: the one the CLI or `quarry mcp` runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ConnectionSummary {
    pub name: String,
    pub engine: Engine,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub tags: Vec<String>,
    /// Tagged `prod`: every agent call on it asks.
    pub prod: bool,
    /// Whether a password is stored (never the password itself).
    pub password_stored: bool,
    /// Neon: the project and the branch the connection points at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub neon: Option<NeonConfig>,
    /// Neon: whether an API key is stored (never the key itself).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub neon_api_key_stored: bool,
    /// The server is this cluster service, reached through a Capstan port
    /// forward (`via`): `capstan://kind-dev/shop/service/postgres:5432`.
    /// It is prod when Capstan counts its context as prod.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ConnectionListOutput {
    pub workspace: String,
    pub connections: Vec<ConnectionSummary>,
}

/// `connection.list`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ConnectionList;

impl Action for ConnectionList {
    const ID: &'static str = "connection.list";
    const TITLE: &'static str = "List Connections";
    const DESCRIPTION: &'static str = "Lists the workspace's database connections: engine, host, \
        database, user, tags and whether a password is stored. Never returns passwords.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = ConnectionListInput;
    type Output = ConnectionListOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: ConnectionListInput,
    ) -> BoxFuture<'static, Result<ConnectionListOutput, ActionError>> {
        async move {
            let workspace = open(&cx, input.workspace.as_deref())?;
            let store = store(&cx)?;
            let trust = cx.service::<ConnectionTrust>()?;
            let connections = workspace.connections().map_err(workspace_error)?;
            // Whether the connections through Capstan are prod: its answer
            // of now.
            if let Some(capstan) = trust.capstan() {
                let mut contexts: Vec<&str> = connections
                    .iter()
                    .filter_map(|c| c.via.as_ref().map(|v| v.context.trim()))
                    .collect();
                contexts.sort_unstable();
                contexts.dedup();
                for context in contexts {
                    capstan.refresh(context).await;
                }
            }
            let connections = connections
                .into_iter()
                .map(|c| {
                    trust.note(cx.caller(), &workspace, &c);
                    let c = trust.apply(&workspace, c);
                    let password_stored = c.file.engine.driver().needs_password()
                        && store
                            .contains(&workspace.password_key(&c.name))
                            .unwrap_or(false);
                    let neon_api_key_stored = c.file.neon.is_some()
                        && store
                            .contains(&workspace.neon_api_key(&c.name))
                            .unwrap_or(false);
                    ConnectionSummary {
                        prod: c.is_prod(),
                        name: c.name,
                        engine: c.file.engine,
                        host: c.file.host,
                        port: c.file.port,
                        database: c.file.database,
                        user: c.file.user,
                        path: c.file.path,
                        tags: c.file.tags,
                        password_stored,
                        neon: c.file.neon,
                        neon_api_key_stored,
                        via: c.via.as_ref().map(capstan_api::ServiceRef::identity),
                    }
                })
                .collect();
            Ok(ConnectionListOutput {
                workspace: workspace.manifest().name.clone(),
                connections,
            })
        }
        .boxed()
    }
}

// ---------------------------------------------------------------- connection.test

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionInput {
    /// The workspace: the absolute path of the directory holding
    /// quarry.toml. Default: the one the CLI or `quarry mcp` runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// The connection name (`connections/<name>.toml`).
    pub connection: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ConnectionTestOutput {
    pub connection: String,
    pub engine: Engine,
    pub server_version: String,
    /// What the engine enforces on the server: read-only sessions,
    /// statement timeouts, row limits, cost estimates, branches.
    pub capabilities: Capabilities,
    pub elapsed_ms: u64,
}

/// `connection.test`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ConnectionTest;

impl Action for ConnectionTest {
    const ID: &'static str = "connection.test";
    const TITLE: &'static str = "Test Connection";
    const DESCRIPTION: &'static str = "Connects (read-only) and returns the server version and \
        what the engine enforces (capabilities; `branches` for Neon connections).";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = ConnectionInput;
    type Output = ConnectionTestOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: ConnectionInput,
    ) -> BoxFuture<'static, Result<ConnectionTestOutput, ActionError>> {
        async move {
            let started = Instant::now();
            let workspace = open(&cx, input.workspace.as_deref())?;
            check_target(
                &cx,
                &workspace,
                &serde_json::json!({ "connection": input.connection }),
            )?;
            let connection = connection_for(&cx, &workspace, &input.connection)?;
            let limits = limits(&workspace, None, None);
            let mut db = connect(&cx, &workspace, &connection, true, limits).await?;
            let version = db.server_version().await.map_err(engine_error);
            db.close().await;
            Ok(ConnectionTestOutput {
                connection: connection.name,
                engine: connection.file.engine,
                server_version: version?,
                capabilities: connection.file.capabilities(),
                elapsed_ms: elapsed_ms(started),
            })
        }
        .boxed()
    }
}

// ---------------------------------------------------------------- schema.describe

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SchemaDescribeInput {
    /// The workspace: the absolute path of the directory holding
    /// quarry.toml. Default: the one the CLI or `quarry mcp` runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub connection: String,
    /// Only this schema (Postgres) or database (MySQL; default: the
    /// connection's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// Only this table or view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct SchemaDescribeOutput {
    pub connection: String,
    pub engine: Engine,
    pub tables: Vec<TableInfo>,
}

/// `schema.describe`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SchemaDescribe;

impl Action for SchemaDescribe {
    const ID: &'static str = "schema.describe";
    const TITLE: &'static str = "Describe Schema";
    const DESCRIPTION: &'static str = "Tables and views with their columns, indexes and foreign \
        keys. Filter with `schema` (Postgres schema, MySQL database) and `table`. Read-only.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = SchemaDescribeInput;
    type Output = SchemaDescribeOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: SchemaDescribeInput,
    ) -> BoxFuture<'static, Result<SchemaDescribeOutput, ActionError>> {
        async move {
            let workspace = open(&cx, input.workspace.as_deref())?;
            let raw = serde_json::to_value(&input).unwrap_or_default();
            check_target(&cx, &workspace, &raw)?;
            let connection = connection_for(&cx, &workspace, &input.connection)?;
            let limits = limits(&workspace, None, None);
            let mut db = connect(&cx, &workspace, &connection, true, limits).await?;
            let filter = schema::Filter {
                schema: input.schema,
                table: input.table,
            };
            let tables = db.describe(&filter, limits).await.map_err(engine_error);
            db.close().await;
            Ok(SchemaDescribeOutput {
                connection: connection.name,
                engine: connection.file.engine,
                tables: tables?,
            })
        }
        .boxed()
    }
}

// ---------------------------------------------------------------- query.run

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueryRunInput {
    /// The workspace: the absolute path of the directory holding
    /// quarry.toml. Default: the one the CLI or `quarry mcp` runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub connection: String,
    /// The SQL to run (one or more statements). Give this or `query`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sql: Option<String>,
    /// A saved query: `queries/<query>.sql`. Give this or `sql`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Most rows to return (default from quarry.toml, 500; at most 10000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Statement timeout in milliseconds (default from quarry.toml, 30000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct QueryRunOutput {
    pub connection: String,
    /// The script's classification: `read`, `write`, `ddl` or `unknown`.
    pub kind: StatementKind,
    pub statements: usize,
    /// Whether it ran on a read-only connection.
    pub read_only: bool,
    pub result_sets: Vec<ResultSet>,
    pub rows_affected: u64,
    pub row_count: u64,
    /// The row limit cut the results short.
    pub truncated: bool,
    pub elapsed_ms: u64,
}

/// `query.run`.
#[derive(Debug, Clone, Copy, Default)]
pub struct QueryRun;

impl Action for QueryRun {
    const ID: &'static str = "query.run";
    const TITLE: &'static str = "Run Query";
    const DESCRIPTION: &'static str = "Runs SQL (inline `sql` or a saved `query`) on a \
        connection. Reads run read-only; writes, DDL and SQL that can't be classified need the \
        user's approval when an agent asks, and so does anything on a connection tagged prod. \
        Rows are capped (`limit`) and statements time out (`timeout_ms`).";
    // A database write leaves the process; the policy looks at the SQL.
    const SIDE_EFFECT: SideEffect = SideEffect::External;
    type Input = QueryRunInput;
    type Output = QueryRunOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: QueryRunInput,
    ) -> BoxFuture<'static, Result<QueryRunOutput, ActionError>> {
        async move {
            let started = Instant::now();
            let workspace = open(&cx, input.workspace.as_deref())?;
            let raw = serde_json::to_value(&input).unwrap_or_default();
            let approved = check_target(&cx, &workspace, &raw)?;
            after_target_check(&cx);
            let connection = connection_for(&cx, &workspace, &input.connection)?;
            let sql = sql_to_run(&cx, &workspace, &raw, approved)?;
            let classification = classify(connection.file.engine, &sql);
            if classification.statements == 0
                && let Some(e) = &classification.parse_error
                && e == "no statement"
            {
                return Err(ActionError::invalid_input("the SQL holds no statement"));
            }
            let read_only = classification.kind.is_read();
            let limits = limits(&workspace, input.limit, input.timeout_ms);
            let mut db = connect(&cx, &workspace, &connection, read_only, limits).await?;
            let result = db.run(&sql, read_only, limits).await;
            db.close().await;
            let out = result.map_err(engine_error)?;
            crate::product::emit(
                &cx,
                crate::product::DomainEvent::QueryFinished {
                    connection: connection.name.clone(),
                    kind: classification.kind,
                    row_count: out.row_count,
                    rows_affected: out.rows_affected,
                    truncated: out.truncated,
                },
            );
            Ok(QueryRunOutput {
                connection: connection.name,
                kind: classification.kind,
                statements: classification.statements,
                read_only,
                result_sets: out.result_sets,
                rows_affected: out.rows_affected,
                row_count: out.row_count,
                truncated: out.truncated,
                elapsed_ms: elapsed_ms(started),
            })
        }
        .boxed()
    }
}

// ---------------------------------------------------------------- query.explain

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueryExplainInput {
    /// The workspace: the absolute path of the directory holding
    /// quarry.toml. Default: the one the CLI or `quarry mcp` runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub connection: String,
    /// One statement. Give this or `query`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sql: Option<String>,
    /// A saved query name. Give this or `sql`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct QueryExplainOutput {
    pub connection: String,
    /// The classification of the explained statement (it is not run).
    pub kind: StatementKind,
    #[serde(flatten)]
    pub plan: Plan,
}

/// `query.explain`.
#[derive(Debug, Clone, Copy, Default)]
pub struct QueryExplain;

impl Action for QueryExplain {
    const ID: &'static str = "query.explain";
    const TITLE: &'static str = "Explain Query";
    const DESCRIPTION: &'static str = "The query plan of one statement (SELECT, INSERT, UPDATE, \
        DELETE), without running it: Postgres EXPLAIN (FORMAT JSON), MySQL EXPLAIN FORMAT=JSON, \
        SQLite EXPLAIN QUERY PLAN, DuckDB EXPLAIN.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = QueryExplainInput;
    type Output = QueryExplainOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: QueryExplainInput,
    ) -> BoxFuture<'static, Result<QueryExplainOutput, ActionError>> {
        async move {
            let workspace = open(&cx, input.workspace.as_deref())?;
            let raw = serde_json::to_value(&input).unwrap_or_default();
            let approved = check_target(&cx, &workspace, &raw)?;
            after_target_check(&cx);
            let connection = connection_for(&cx, &workspace, &input.connection)?;
            let sql = sql_to_run(&cx, &workspace, &raw, approved)?;
            let statements = classify::parse(connection.file.engine, &sql).map_err(|e| {
                ActionError::invalid_input(format!("cannot parse the statement: {e}"))
            })?;
            let [statement] = statements.as_slice() else {
                return Err(ActionError::invalid_input(format!(
                    "query.explain takes exactly one statement, got {}",
                    statements.len()
                )));
            };
            // Only plannable statements, and never `EXPLAIN ANALYZE ...`
            // smuggled in: the text sent is the parsed statement, printed
            // back.
            use sqlparser::ast::Statement as S;
            if !matches!(
                statement,
                S::Query(_) | S::Insert(_) | S::Update(_) | S::Delete(_) | S::Merge(_)
            ) {
                return Err(ActionError::invalid_input(
                    "query.explain takes a SELECT, INSERT, UPDATE, DELETE or MERGE",
                ));
            }
            let kind = classify::statement_kind_in(connection.file.engine, statement);
            let limits = limits(&workspace, None, None);
            let mut db = connect(&cx, &workspace, &connection, true, limits).await?;
            let plan = db.explain(&statement.to_string(), limits).await;
            db.close().await;
            Ok(QueryExplainOutput {
                connection: connection.name,
                kind,
                plan: plan.map_err(engine_error)?,
            })
        }
        .boxed()
    }
}

// ---------------------------------------------------------------- query.list

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueryListInput {
    /// The workspace: the absolute path of the directory holding
    /// quarry.toml. Default: the one the CLI or `quarry mcp` runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Only queries under `queries/<folder>/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct QueryListOutput {
    pub queries: Vec<SavedQuery>,
}

/// `query.list`.
#[derive(Debug, Clone, Copy, Default)]
pub struct QueryList;

impl Action for QueryList {
    const ID: &'static str = "query.list";
    const TITLE: &'static str = "List Saved Queries";
    const DESCRIPTION: &'static str = "Lists the saved queries in queries/ (names `query.run` \
        takes as `query`), with the leading `--` comment of each as its description.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = QueryListInput;
    type Output = QueryListOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: QueryListInput,
    ) -> BoxFuture<'static, Result<QueryListOutput, ActionError>> {
        async move {
            let workspace = open(&cx, input.workspace.as_deref())?;
            let queries = workspace
                .saved_queries(input.folder.as_deref())
                .map_err(workspace_error)?;
            Ok(QueryListOutput { queries })
        }
        .boxed()
    }
}

// ---------------------------------------------------------------- query.get

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueryGetInput {
    /// The workspace: the absolute path of the directory holding
    /// quarry.toml. Default: the one the CLI or `quarry mcp` runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// The saved query's name, as `query.list` gives it (`reports/top`).
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct QueryGetOutput {
    /// The name `query.run` takes.
    pub name: String,
    /// The file, relative to the workspace root.
    pub path: String,
    /// The leading `--` comment lines, joined; absent if there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The file's text, comments included.
    pub sql: String,
}

/// `query.get`.
#[derive(Debug, Clone, Copy, Default)]
pub struct QueryGet;

impl Action for QueryGet {
    const ID: &'static str = "query.get";
    const TITLE: &'static str = "Get Saved Query";
    const DESCRIPTION: &'static str = "Returns a saved query's SQL (the whole file) with its \
        name, path and description, without running it.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = QueryGetInput;
    type Output = QueryGetOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: QueryGetInput,
    ) -> BoxFuture<'static, Result<QueryGetOutput, ActionError>> {
        async move {
            let workspace = open(&cx, input.workspace.as_deref())?;
            let (query, sql) = workspace
                .saved_query_file(&input.name)
                .map_err(workspace_error)?;
            Ok(QueryGetOutput {
                name: query.name,
                path: query.path,
                description: query.description,
                sql,
            })
        }
        .boxed()
    }
}

// ---------------------------------------------------------------- query.save

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuerySaveInput {
    /// The workspace: the absolute path of the directory holding
    /// quarry.toml. Default: the one the CLI or `quarry mcp` runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// The query's name: `queries/<name>.sql` (letters, digits, `-`, `_`,
    /// and `/` for folders).
    pub name: String,
    /// The SQL to save. A leading `--` comment becomes its description.
    pub sql: String,
    /// Replace an existing query of that name (default: fail).
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct QuerySaveOutput {
    pub name: String,
    /// The file, relative to the workspace root.
    pub path: String,
}

/// `query.save`.
#[derive(Debug, Clone, Copy, Default)]
pub struct QuerySave;

impl Action for QuerySave {
    const ID: &'static str = "query.save";
    const TITLE: &'static str = "Save Query";
    const DESCRIPTION: &'static str = "Saves SQL as queries/<name>.sql without running it. Fails \
        if the query exists unless `overwrite`. Agents need the user's approval.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = QuerySaveInput;
    type Output = QuerySaveOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: QuerySaveInput,
    ) -> BoxFuture<'static, Result<QuerySaveOutput, ActionError>> {
        async move {
            if input.sql.trim().is_empty() {
                return Err(ActionError::invalid_input("the SQL is empty"));
            }
            let workspace = open(&cx, input.workspace.as_deref())?;
            let path = workspace
                .save_query(&input.name, &input.sql, input.overwrite)
                .map_err(workspace_error)?;
            let name = input
                .name
                .strip_suffix(".sql")
                .unwrap_or(&input.name)
                .to_owned();
            Ok(QuerySaveOutput {
                path: relative(&workspace, &path),
                name,
            })
        }
        .boxed()
    }
}

pub(crate) fn relative(workspace: &Workspace, path: &std::path::Path) -> String {
    path.strip_prefix(workspace.root())
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

// ---------------------------------------------------------------- connection.add

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionAddInput {
    /// The workspace: the absolute path of the directory holding
    /// quarry.toml. Default: the one the CLI or `quarry mcp` runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// The connection name: `connections/<name>.toml`.
    pub name: String,
    pub engine: Engine,
    /// Postgres/MySQL: server host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Postgres/MySQL: server port (default 5432 / 3306).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Postgres/MySQL: database name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    /// Postgres/MySQL: user name (a read-only role is recommended for agents).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// SQLite/DuckDB: the database file, relative to the workspace, or
    /// `:memory:`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Postgres/MySQL: `disable`, `prefer`, `require`, `verify-ca`,
    /// `verify-full` (MySQL also takes `disabled`, `preferred`, `required`,
    /// `verify_ca`, `verify_identity`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sslmode: Option<String>,
    /// Labels; `prod` makes every agent call on the connection ask.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Postgres on Neon: the project (and branch) for `branch.*`. The API
    /// key is set by the user, never here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub neon: Option<NeonConfig>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ConnectionAddOutput {
    pub name: String,
    /// The file, relative to the workspace root.
    pub path: String,
    /// Whether the connection still needs a password (Postgres, MySQL): set it
    /// with `quarry connection password <name>`.
    pub needs_password: bool,
}

/// `connection.add`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ConnectionAdd;

impl Action for ConnectionAdd {
    const ID: &'static str = "connection.add";
    const TITLE: &'static str = "Add Connection";
    const DESCRIPTION: &'static str = "Creates connections/<name>.toml. Never takes a password: \
        the user sets it with `quarry connection password <name>`. Fails if the connection \
        exists. Agents need the user's approval every time.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = ConnectionAddInput;
    type Output = ConnectionAddOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: ConnectionAddInput,
    ) -> BoxFuture<'static, Result<ConnectionAddOutput, ActionError>> {
        async move {
            let file = ConnectionFile {
                engine: input.engine,
                host: input.host,
                port: input.port,
                database: input.database,
                user: input.user,
                path: input.path,
                sslmode: input.sslmode,
                tags: input.tags,
                neon: input.neon,
            };
            file.engine
                .driver()
                .check(&file)
                .map_err(ActionError::invalid_input)?;
            let workspace = open(&cx, input.workspace.as_deref())?;
            let path = workspace
                .add_connection(&input.name, &file)
                .map_err(workspace_error)?;
            Ok(ConnectionAddOutput {
                name: input.name,
                path: relative(&workspace, &path),
                needs_password: file.engine.driver().needs_password(),
            })
        }
        .boxed()
    }
}

// ---------------------------------------------------------------- connection.trust

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct TrustConnectionOutput {
    pub connection: String,
    /// What the connection's password and Neon API key are now sent to:
    /// engine, user, host, port, database (and Neon project).
    pub fingerprint: String,
    /// What they were sent to before, when it was something else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced: Option<String>,
    /// The `prod` tags pinned for it: they count whatever the connection
    /// file says, until the user confirms it again.
    pub pinned_tags: Vec<String>,
}

/// `connection.trust`: the user confirms a connection as its file says
/// now ([`crate::trust`]). The user's own clients only.
#[derive(Debug, Clone, Copy, Default)]
pub struct TrustConnection;

impl Action for TrustConnection {
    const ID: &'static str = "connection.trust";
    const TITLE: &'static str = "Trust Connection";
    const DESCRIPTION: &'static str = "Confirms a connection as its file says now: its stored \
        password and Neon API key are sent to this server (engine, user, host, port, database, \
        Neon project), and its `prod` tags are pinned (a tag removed from the file stops \
        counting). Needed after the connection's server changes. The user only.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = ConnectionInput;
    type Output = TrustConnectionOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: ConnectionInput,
    ) -> BoxFuture<'static, Result<TrustConnectionOutput, ActionError>> {
        async move {
            // The policy denies it to agents; this holds under any policy.
            if !cx.caller().acts_for_user() {
                return Err(ActionError::denied(
                    "only the user confirms which server a connection's password goes to",
                ));
            }
            let workspace = open(&cx, input.workspace.as_deref())?;
            let connection = workspace
                .connection(&input.connection)
                .map_err(workspace_error)?;
            let (replaced, trusted) = cx
                .service::<ConnectionTrust>()?
                .trust(cx.caller(), &workspace, &connection)
                .map_err(|e| match e {
                    windlass_core::trusted::TrustError::NotTheUser => {
                        ActionError::denied(e.to_string())
                    }
                    windlass_core::trusted::TrustError::Io(_) => ActionError::failed(e.to_string()),
                })?;
            Ok(TrustConnectionOutput {
                connection: connection.name,
                fingerprint: trusted.fingerprint,
                replaced,
                pinned_tags: trusted.pinned,
            })
        }
        .boxed()
    }
}

// ---------------------------------------------------------------- secret.set / secret.delete

/// Which secret of a connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SecretKind {
    /// The database password.
    #[default]
    Password,
    /// The Neon API key of a connection with a `[neon]` block.
    NeonApiKey,
}

impl SecretKind {
    fn is_password(&self) -> bool {
        *self == Self::Password
    }
}

fn secret_key(
    workspace: &Workspace,
    connection: &str,
    kind: SecretKind,
) -> windlass_core::secrets::SecretKey {
    match kind {
        SecretKind::Password => workspace.password_key(connection),
        SecretKind::NeonApiKey => workspace.neon_api_key(connection),
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretSetInput {
    /// The workspace: the absolute path of the directory holding
    /// quarry.toml. Default: the one the CLI or `quarry mcp` runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub connection: String,
    /// The password or key. Stored in the secret store only, never echoed.
    pub value: String,
    /// `password` (the default) or `neon_api_key`.
    #[serde(default, skip_serializing_if = "SecretKind::is_password")]
    pub kind: SecretKind,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretDeleteInput {
    /// The workspace: the absolute path of the directory holding
    /// quarry.toml. Default: the one the CLI or `quarry mcp` runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub connection: String,
    /// `password` (the default) or `neon_api_key`.
    #[serde(default, skip_serializing_if = "SecretKind::is_password")]
    pub kind: SecretKind,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct SecretOutput {
    pub connection: String,
    /// Where it went: `keychain`, `memory`, ...
    pub store: String,
}

/// `secret.set`: a connection's password. The user's own clients only.
#[derive(Debug, Clone, Copy, Default)]
pub struct SecretSet;

impl Action for SecretSet {
    const ID: &'static str = "secret.set";
    const TITLE: &'static str = "Set Connection Password";
    const DESCRIPTION: &'static str = "Stores a connection's password (or, with `kind = \
        neon_api_key`, its Neon API key) in the secret store. Agents are always denied.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = SecretSetInput;
    type Output = SecretOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: SecretSetInput,
    ) -> BoxFuture<'static, Result<SecretOutput, ActionError>> {
        async move {
            let workspace = open(&cx, input.workspace.as_deref())?;
            let connection = connection_for(&cx, &workspace, &input.connection)?;
            if input.kind == SecretKind::NeonApiKey && connection.file.neon.is_none() {
                return Err(ActionError::invalid_input(format!(
                    "connection {:?} has no [neon] block: a Neon API key is for Neon connections",
                    connection.name
                )));
            }
            // Stored for the server the connection names now, if that is
            // the one the user confirmed (or the first one recorded): a
            // connection repointed since asks for `quarry connection trust`
            // first, so a password typed in doesn't follow an edit the user
            // never saw.
            cx.service::<ConnectionTrust>()?
                .check_secret(cx.caller(), &workspace, &connection)?;
            let store = store(&cx)?;
            store
                .set(
                    &secret_key(&workspace, &connection.name, input.kind),
                    &Secret::new(input.value),
                )
                .map_err(|e| ActionError::failed(e.to_string()))?;
            Ok(SecretOutput {
                connection: connection.name,
                store: store.kind().to_owned(),
            })
        }
        .boxed()
    }
}

/// `secret.delete`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SecretDelete;

impl Action for SecretDelete {
    const ID: &'static str = "secret.delete";
    const TITLE: &'static str = "Delete Connection Password";
    const DESCRIPTION: &'static str = "Removes a connection's password (or its Neon API key) \
        from the secret store. Agents are always denied.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = SecretDeleteInput;
    type Output = SecretOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: SecretDeleteInput,
    ) -> BoxFuture<'static, Result<SecretOutput, ActionError>> {
        async move {
            let workspace = open(&cx, input.workspace.as_deref())?;
            let store = store(&cx)?;
            store
                .delete(&secret_key(&workspace, &input.connection, input.kind))
                .map_err(|e| ActionError::failed(e.to_string()))?;
            Ok(SecretOutput {
                connection: input.connection,
                store: store.kind().to_owned(),
            })
        }
        .boxed()
    }
}

// ---------------------------------------------------------------- workspace.init

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceInitInput {
    /// The directory to create the workspace in (created if missing).
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Also add a SQLite connection named `local` on this file (relative
    /// to the workspace).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sqlite: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceInitOutput {
    /// Whether agents may use it (created by the user's own client).
    pub known: bool,
    pub root: String,
    pub id: String,
    pub name: String,
}

/// `workspace.init`.
#[derive(Debug, Clone, Copy, Default)]
pub struct WorkspaceInit;

impl Action for WorkspaceInit {
    const ID: &'static str = "workspace.init";
    const TITLE: &'static str = "New Workspace";
    const DESCRIPTION: &'static str = "Creates a Quarry workspace: quarry.toml, connections/ and queries/. Created by the \
        user, it is approved for agents; created by an agent, it waits for `quarry workspace add`.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = WorkspaceInitInput;
    type Output = WorkspaceInitOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: WorkspaceInitInput,
    ) -> BoxFuture<'static, Result<WorkspaceInitOutput, ActionError>> {
        async move {
            let root = std::path::PathBuf::from(&input.path);
            let workspace =
                Workspace::init(&root, input.name.as_deref()).map_err(workspace_error)?;
            if let Some(path) = input.sqlite {
                workspace
                    .write_connection(
                        "local",
                        &crate::workspace::ConnectionFile {
                            engine: Engine::Sqlite,
                            host: None,
                            port: None,
                            database: None,
                            user: None,
                            path: Some(path),
                            sslmode: None,
                            tags: vec!["dev".to_owned()],
                            neon: None,
                        },
                    )
                    .map_err(workspace_error)?;
            }
            // The user's own workspace is approved for agents; one an agent
            // created waits for `quarry workspace add`.
            let known = if cx.caller().acts_for_user() {
                cx.service::<KnownWorkspaces>()?
                    .add(&workspace)
                    .map_err(|e| {
                        ActionError::failed(format!("cannot record the workspace: {e}"))
                    })?;
                true
            } else {
                false
            };
            Ok(WorkspaceInitOutput {
                known,
                root: workspace.root().display().to_string(),
                id: workspace.manifest().id.clone(),
                name: workspace.manifest().name.clone(),
            })
        }
        .boxed()
    }
}

// ---------------------------------------------------------------- workspace.add

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceAddInput {
    /// The workspace directory (absolute; holds quarry.toml).
    pub path: String,
}

/// `workspace.add`: approves a workspace for agents. The user only.
#[derive(Debug, Clone, Copy, Default)]
pub struct WorkspaceAdd;

impl Action for WorkspaceAdd {
    const ID: &'static str = "workspace.add";
    const TITLE: &'static str = "Approve Workspace for Agents";
    const DESCRIPTION: &'static str = "Lets agents and MCP clients use the workspace at `path`, \
        as long as its quarry.toml keeps its id and place. The user only.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = WorkspaceAddInput;
    type Output = KnownWorkspace;

    fn run(
        &self,
        cx: ActionContext,
        input: WorkspaceAddInput,
    ) -> BoxFuture<'static, Result<KnownWorkspace, ActionError>> {
        async move {
            // The policy denies it to agents; this holds under any policy.
            if !cx.caller().acts_for_user() {
                return Err(ActionError::denied(
                    "only the user approves workspaces for agents",
                ));
            }
            let workspace = cx
                .service::<WorkspaceHandle>()?
                .open_named(Some(&input.path))
                .map_err(workspace_error)?;
            cx.service::<KnownWorkspaces>()?
                .add_for(cx.caller(), &workspace)
                .map_err(|e| match e {
                    AddRootError::NotTheUser => {
                        ActionError::denied("only the user approves workspaces for agents")
                    }
                    AddRootError::Io(e) => {
                        ActionError::failed(format!("cannot record the workspace: {e}"))
                    }
                })
        }
        .boxed()
    }
}
