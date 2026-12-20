//! Talking to databases through `sqlx`: connecting, running scripts with a
//! row limit and a timeout, explaining, describing the schema.
//!
//! Every engine implements [`Driver`]: its SQL dialect and dangerous
//! functions (for [`crate::classify`]), how a connection file is checked,
//! whether it needs a password, how to connect, and its [`Capabilities`]:
//! what it can enforce on the server. A connection is a [`Session`] behind
//! [`Db`], which applies the deadline the same way for every engine.
//! Callers read capabilities instead of matching on engine names.
//!
//! | engine | read-only session | statement timeout | server-side row limit | cost estimate | branches |
//! |---|---|---|---|---|---|
//! | SQLite ([`sqlite`]) | yes | yes | yes | no | no |
//! | Postgres ([`postgres`]) | yes | yes | yes | partial | no |
//! | MySQL/MariaDB ([`mysql`]) | yes | yes | partial | partial | no |
//! | DuckDB ([`duckdb`]) | yes | yes | yes | no | no |
//! | Neon (Postgres with `[neon]`) | yes | yes | yes | partial | yes |
//!
//! Each engine's module says how it gets there; Neon is Postgres, and its
//! branches go through the Neon API ([`crate::neon`]). One connection per
//! call: Quarry's CLI is one-shot, so there is no pool yet.

pub mod duckdb;
pub mod mysql;
pub mod postgres;
pub mod sqlite;

use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};
use sqlparser::ast::Statement;
use sqlparser::dialect::Dialect;
use sqlx::{AssertSqlSafe, Column, Either, Row, SqlSafeStr, TypeInfo};
use windlass_core::secrets::Secret;

use crate::classify::{self, StatementKind};
use crate::schema::{self, TableInfo};
use crate::workspace::{Connection, ConnectionFile, Engine, Workspace};

/// Errors talking to a database. Messages never contain the password: the
/// connect path scrubs it from driver errors.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("connection {connection:?} is misconfigured: {message}")]
    Config { connection: String, message: String },
    #[error("cannot connect to {connection:?}: {message}")]
    Connect { connection: String, message: String },
    #[error("{0}")]
    Database(String),
    #[error("the statement did not finish within {0} ms")]
    Timeout(u64),
}

/// Row limit and timeout for one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub row_limit: u32,
    pub timeout: Duration,
}

/// How far an engine enforces something on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    /// Always.
    Yes,
    /// In some cases; the engine's docs say which.
    Partial,
    /// Not at all.
    No,
}

/// What an engine can enforce or offer, so the policy and the UI don't
/// match on engine names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Capabilities {
    /// Reads run in a session or transaction the database keeps read-only.
    pub read_only_session: Support,
    /// The database stops a statement at the timeout (not only the client).
    pub statement_timeout: Support,
    /// The database stops producing rows at the row limit.
    pub server_row_limit: Support,
    /// `query.explain` reports a cost the planner estimated.
    pub cost_estimate: Support,
    /// Throwaway copies of the database (Neon branches).
    pub branches: Support,
}

/// What [`Driver::connect`] gets.
#[derive(Debug, Clone, Copy)]
pub struct ConnectArgs<'a> {
    pub workspace: &'a Workspace,
    pub connection: &'a Connection,
    /// From the secret store.
    pub password: Option<&'a Secret>,
    pub read_only: bool,
    /// Keep the engine away from the machine: no files, URLs, other
    /// databases or extensions besides the database itself (DuckDB, which
    /// runs in this process). Always on for reads; on for agents' writes
    /// too ([`connect_sandboxed`]).
    pub sandboxed: bool,
    pub limits: Limits,
}

impl ConnectArgs<'_> {
    /// [`EngineError::Config`] for this connection.
    pub fn config(&self, message: impl Into<String>) -> EngineError {
        EngineError::Config {
            connection: self.connection.name.clone(),
            message: message.into(),
        }
    }

    /// [`EngineError::Connect`] for this connection, the password scrubbed.
    pub fn fail(&self, e: sqlx::Error) -> EngineError {
        EngineError::Connect {
            connection: self.connection.name.clone(),
            message: scrub(&e.to_string(), self.password),
        }
    }
}

/// One database engine. Implementations are unit structs; get one with
/// [`Engine::driver`].
pub trait Driver: Send + Sync + 'static {
    fn engine(&self) -> Engine;

    fn capabilities(&self) -> Capabilities;

    /// The `sqlparser` dialect statements are classified in.
    fn dialect(&self) -> Box<dyn Dialect>;

    /// Built-in functions with side effects ([`classify`]): a statement
    /// that calls one is `unknown`. Entries ending in `*` are prefixes.
    fn dangerous_functions(&self) -> &'static [&'static str];

    /// The kind of one parsed statement in this engine.
    fn statement_kind(&self, statement: &Statement) -> StatementKind {
        classify::statement_kind(statement)
    }

    /// `sql` as the classifier should read it, for dialects whose comments
    /// can hold code (MySQL: MariaDB's `/*M! ... */`). Must keep byte
    /// offsets.
    fn normalize<'a>(&self, sql: &'a str) -> std::borrow::Cow<'a, str> {
        std::borrow::Cow::Borrowed(sql)
    }

    /// Whether connections log in with a password from the secret store.
    fn needs_password(&self) -> bool;

    /// Checks a connection file's fields (`connection.add`).
    fn check(&self, file: &ConnectionFile) -> Result<(), String>;

    /// Opens a connection. [`connect`] bounds it by the timeout.
    fn connect<'a>(
        &'a self,
        args: ConnectArgs<'a>,
    ) -> BoxFuture<'a, Result<Box<dyn Session>, EngineError>>;
}

/// An open connection of one engine. [`Db`] wraps every call in the
/// deadline.
pub trait Session: Send {
    /// The server's version string.
    fn server_version(&mut self) -> BoxFuture<'_, Result<String, EngineError>>;

    /// Runs `sql` (one or more statements), returning at most `row_limit`
    /// rows. `read_only`: the classifier saw only reads.
    fn run<'a>(
        &'a mut self,
        sql: &'a str,
        read_only: bool,
        row_limit: u32,
    ) -> BoxFuture<'a, Result<RunOutput, EngineError>>;

    /// `schema.describe`.
    fn describe<'a>(
        &'a mut self,
        filter: &'a schema::Filter,
    ) -> BoxFuture<'a, Result<Vec<TableInfo>, EngineError>>;

    /// The plan of one statement, never executing it.
    fn explain<'a>(&'a mut self, statement: &'a str) -> BoxFuture<'a, Result<Plan, EngineError>>;

    /// Called before work under a deadline. SQLite runs statements on a
    /// worker thread that dropping the future doesn't stop: its guard
    /// interrupts it at the deadline or once dropped.
    fn arm_interrupt(
        &mut self,
        _timeout: Duration,
    ) -> BoxFuture<'_, Result<Option<Interrupt>, EngineError>> {
        Box::pin(async { Ok(None) })
    }

    /// Called when the client-side deadline passed and the work was
    /// dropped: stop what the server may still be running (MySQL kills
    /// the connection). The connection may be mid-result.
    fn cancel(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    /// Closes the connection, ignoring errors (it may be mid-result).
    fn close(self: Box<Self>) -> BoxFuture<'static, ()>;
}

impl Engine {
    /// This engine's driver.
    pub fn driver(self) -> &'static dyn Driver {
        match self {
            Self::Sqlite => &sqlite::Sqlite,
            Self::Postgres => &postgres::Postgres,
            Self::Mysql => &mysql::MySql,
            Self::Duckdb => &duckdb::DuckDb,
        }
    }

    /// What this engine can enforce ([`Driver::capabilities`]).
    pub fn capabilities(self) -> Capabilities {
        self.driver().capabilities()
    }
}

/// One result column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResultColumn {
    pub name: String,
    /// The engine's type name (`INT4`, `TEXT`, ...); may be empty for
    /// expressions in SQLite.
    pub data_type: String,
}

/// The rows of one statement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ResultSet {
    pub columns: Vec<ResultColumn>,
    /// Row values in column order: numbers, strings, booleans, JSON or
    /// null. BLOBs become `"<N bytes>"`.
    pub rows: Vec<Vec<Value>>,
}

/// What a script returned.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunOutput {
    /// One entry per statement that returned rows.
    pub result_sets: Vec<ResultSet>,
    /// Rows changed by every statement together.
    pub rows_affected: u64,
    /// Whether the row limit cut the results short.
    pub truncated: bool,
    /// Rows returned in all result sets.
    pub row_count: u64,
}

impl RunOutput {
    pub(crate) fn empty() -> Self {
        Self {
            result_sets: Vec::new(),
            rows_affected: 0,
            truncated: false,
            row_count: 0,
        }
    }
}

/// A query plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Plan {
    /// Postgres: the `EXPLAIN (FORMAT JSON)` document. MySQL/MariaDB: the
    /// `EXPLAIN FORMAT=JSON` document. SQLite: the `EXPLAIN QUERY PLAN`
    /// rows (`id`, `parent`, `detail`). DuckDB: the `EXPLAIN (FORMAT JSON)`
    /// document.
    pub plan: Value,
    /// The plan as text, indented.
    pub text: String,
}

/// An open connection.
pub struct Db {
    engine: Engine,
    session: Box<dyn Session>,
}

impl std::fmt::Debug for Db {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Db").field("engine", &self.engine).finish()
    }
}

/// Opens `connection`. `password` comes from the secret store.
pub async fn connect(
    workspace: &Workspace,
    connection: &Connection,
    password: Option<&Secret>,
    read_only: bool,
    limits: Limits,
) -> Result<Db, EngineError> {
    connect_sandboxed(
        workspace, connection, password, read_only, read_only, limits,
    )
    .await
}

/// [`connect`], sandboxed ([`ConnectArgs::sandboxed`]) whatever
/// `read_only` says; a read-only connection always is.
pub async fn connect_sandboxed(
    workspace: &Workspace,
    connection: &Connection,
    password: Option<&Secret>,
    read_only: bool,
    sandboxed: bool,
    limits: Limits,
) -> Result<Db, EngineError> {
    let engine = connection.file.engine;
    let args = ConnectArgs {
        workspace,
        connection,
        password,
        read_only,
        sandboxed: sandboxed || read_only,
        limits,
    };
    let session = tokio::time::timeout(limits.timeout, engine.driver().connect(args))
        .await
        .map_err(|_| EngineError::Timeout(millis(limits.timeout)))??;
    Ok(Db { engine, session })
}

impl Db {
    /// The engine this connection talks to.
    pub fn engine(&self) -> Engine {
        self.engine
    }

    /// The server's version string.
    pub async fn server_version(&mut self) -> Result<String, EngineError> {
        self.session.server_version().await
    }

    /// Runs `sql` (one or more statements) within the limits. With
    /// `read_only`, the engine runs it read-only and stops the server at
    /// the row limit where it can (plus one row, to report `truncated`).
    pub async fn run(
        &mut self,
        sql: &str,
        read_only: bool,
        limits: Limits,
    ) -> Result<RunOutput, EngineError> {
        let started = Instant::now();
        let interrupt = self.session.arm_interrupt(limits.timeout).await?;
        let result = tokio::time::timeout(
            limits.timeout,
            self.session.run(sql, read_only, limits.row_limit),
        )
        .await;
        self.finish(result, interrupt, started, limits).await
    }

    /// Describes the schema (`schema.describe`) within the timeout.
    pub async fn describe(
        &mut self,
        filter: &schema::Filter,
        limits: Limits,
    ) -> Result<Vec<TableInfo>, EngineError> {
        let started = Instant::now();
        let interrupt = self.session.arm_interrupt(limits.timeout).await?;
        let result = tokio::time::timeout(limits.timeout, self.session.describe(filter)).await;
        self.finish(result, interrupt, started, limits).await
    }

    /// The plan of one statement (already validated and re-serialized by
    /// the caller). Never executes it.
    pub async fn explain(&mut self, statement: &str, limits: Limits) -> Result<Plan, EngineError> {
        let started = Instant::now();
        let interrupt = self.session.arm_interrupt(limits.timeout).await?;
        let result = tokio::time::timeout(limits.timeout, self.session.explain(statement)).await;
        self.finish(result, interrupt, started, limits).await
    }

    async fn finish<T>(
        &mut self,
        result: Result<Result<T, EngineError>, tokio::time::error::Elapsed>,
        interrupt: Option<Interrupt>,
        started: Instant,
        limits: Limits,
    ) -> Result<T, EngineError> {
        drop(interrupt);
        if result.is_err() {
            self.session.cancel().await;
        }
        deadline_result(result, started, limits)
    }

    /// Closes the connection, ignoring errors (it may be mid-result).
    pub async fn close(self) {
        self.session.close().await;
    }
}

/// Dropped when the work under a deadline ends (or is dropped): SQLite's
/// progress handler then stops the statement at its next check.
#[derive(Debug)]
pub struct Interrupt(pub(crate) std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for Interrupt {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The result of work run under `limits.timeout`: the client-side deadline
/// or SQLite's interrupt at the deadline are [`EngineError::Timeout`].
fn deadline_result<T>(
    result: Result<Result<T, EngineError>, tokio::time::error::Elapsed>,
    started: Instant,
    limits: Limits,
) -> Result<T, EngineError> {
    let timeout_ms = millis(limits.timeout);
    match result {
        Err(_) => Err(EngineError::Timeout(timeout_ms)),
        // SQLite's progress handler stopped it at the deadline.
        Ok(Err(EngineError::Database(m)))
            if m.contains("interrupted") && started.elapsed() >= limits.timeout =>
        {
            Err(EngineError::Timeout(timeout_ms))
        }
        Ok(result) => result,
    }
}

/// One statement of a read script: its text, and whether it is a query
/// (`SELECT`, `VALUES`, `TABLE`, `WITH ... SELECT`) the engine can bound on
/// the server.
pub(crate) struct Piece<'a> {
    pub(crate) text: &'a str,
    pub(crate) query: bool,
}

/// `sql` cut into statements, each checked to parse as exactly one in
/// `engine`'s dialect; `None` if the cut disagrees with the parser (the
/// caller then runs the script whole).
pub(crate) fn read_pieces(engine: Engine, sql: &str) -> Option<Vec<Piece<'_>>> {
    let texts = classify::split_statements(engine, sql)?;
    if texts.is_empty() {
        return None;
    }
    texts
        .into_iter()
        .map(|text| {
            let parsed = classify::parse(engine, text).ok()?;
            let [statement] = parsed.as_slice() else {
                return None;
            };
            Some(Piece {
                text,
                query: matches!(statement, Statement::Query(_)),
            })
        })
        .collect()
}

fn sql_str(sql: &str) -> sqlx::SqlStr {
    AssertSqlSafe(sql.to_owned()).into_sql_str()
}

/// The columns of a statement that returned no rows, from its prepared form.
fn empty_result<S: sqlx::Statement>(statement: Option<S>) -> Vec<ResultSet> {
    let Some(statement) = statement else {
        return Vec::new();
    };
    let columns: Vec<ResultColumn> = statement
        .columns()
        .iter()
        .map(|c| ResultColumn {
            name: c.name().to_owned(),
            data_type: c.type_info().name().to_owned(),
        })
        .collect();
    if columns.is_empty() {
        Vec::new()
    } else {
        vec![ResultSet {
            columns,
            rows: Vec::new(),
        }]
    }
}

/// Drains a `fetch_many` stream into result sets, stopping at the first
/// row past `row_limit` (then `truncated`; the stream is left there).
async fn collect<R: Row, Q>(
    stream: &mut BoxStream<'_, Result<Either<Q, R>, sqlx::Error>>,
    row_limit: u32,
    convert: fn(&R) -> Vec<Value>,
    affected: fn(&Q) -> u64,
    error: impl Fn(sqlx::Error) -> EngineError,
) -> Result<RunOutput, EngineError> {
    let mut out = RunOutput::empty();
    // Rows of the current statement, until its `QueryResult` arrives.
    let mut current: Option<ResultSet> = None;
    while let Some(item) = stream.next().await {
        match item.map_err(&error)? {
            Either::Left(result) => {
                out.rows_affected += affected(&result);
                if let Some(set) = current.take() {
                    out.result_sets.push(set);
                }
            }
            Either::Right(row) => {
                if out.row_count >= u64::from(row_limit) {
                    out.truncated = true;
                    break;
                }
                let set = current.get_or_insert_with(|| ResultSet {
                    columns: row
                        .columns()
                        .iter()
                        .map(|c| ResultColumn {
                            name: c.name().to_owned(),
                            data_type: c.type_info().name().to_owned(),
                        })
                        .collect(),
                    rows: Vec::new(),
                });
                set.rows.push(convert(&row));
                out.row_count += 1;
            }
        }
    }
    if let Some(set) = current.take() {
        out.result_sets.push(set);
    }
    Ok(out)
}

pub(crate) fn float(f: f64) -> Value {
    Number::from_f64(f).map_or_else(|| Value::String(f.to_string()), Value::Number)
}

fn db_error(e: sqlx::Error) -> EngineError {
    match e {
        sqlx::Error::Database(db) => EngineError::Database(db.message().to_owned()),
        other => EngineError::Database(other.to_string()),
    }
}

/// Removes the password from a driver message, in case a driver echoes a
/// connection string back.
fn scrub(message: &str, password: Option<&Secret>) -> String {
    match password {
        Some(p) if !p.expose().is_empty() => message.replace(p.expose(), "••••"),
        _ => message.to_owned(),
    }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Milliseconds since `start`.
pub fn elapsed_ms(start: Instant) -> u64 {
    millis(start.elapsed())
}

/// The SSL modes connection files take (`sslmode`), Postgres' names; MySQL
/// also takes its own (`disabled`, `preferred`, `required`, `verify_ca`,
/// `verify_identity`).
pub const SSL_MODES: &[&str] = &[
    "disable",
    "allow",
    "prefer",
    "require",
    "verify-ca",
    "verify-full",
];

/// The checks every server engine shares: no `path`, a known `sslmode`.
fn check_server(file: &ConnectionFile, engine: &str, extra_modes: &[&str]) -> Result<(), String> {
    if file.path.is_some() {
        return Err(format!(
            "`path` is for SQLite and DuckDB; {engine} takes host, port, database and user"
        ));
    }
    if let Some(mode) = &file.sslmode
        && !SSL_MODES.contains(&mode.as_str())
        && !extra_modes.contains(&mode.to_ascii_lowercase().as_str())
    {
        let mut all = SSL_MODES.to_vec();
        all.extend_from_slice(extra_modes);
        return Err(format!(
            "unknown sslmode {mode:?}: use one of {}",
            all.join(", ")
        ));
    }
    Ok(())
}
