//! DuckDB, a file (or `:memory:`) opened in-process through the `duckdb`
//! crate (DuckDB bundled, built from source; opt-in cargo feature
//! `duckdb`, `--features duckdb`). Classification needs no feature.
//!
//! - **Classification:** sqlparser's DuckDB dialect. Reading or writing
//!   files, URLs and other databases makes a statement `unknown`: the
//!   functions in [`DUCKDB_DANGEROUS_FUNCTIONS`] (`read_csv`,
//!   `read_parquet`, `glob`, `getenv`, `query`, the scanners of other
//!   databases, ...), a table named by a path or URL (`FROM 'data.csv'`,
//!   `FROM "s3://bucket/x.parquet"`: DuckDB's replacement scans), every
//!   `COPY` (`TO` writes a file, `FROM` reads one), `ATTACH`/`DETACH`,
//!   `INSTALL`/`LOAD`, `EXPORT`/`IMPORT DATABASE`, secrets, and `PRAGMA`s
//!   other than the introspection ones.
//! - **Read-only:** reads open the file with access mode `READ_ONLY`, with
//!   `enable_external_access = false` (no files, URLs, other databases or
//!   extensions besides the database itself), extension autoloading off and
//!   `lock_configuration = true`, so no statement can turn those back on.
//!   `:memory:` can't be opened read-only (it is empty anyway) and gets the
//!   rest.
//! - **Agents' writes** (a session grant, a user rule) open the file
//!   read-write with the same sandbox: no external access, no extension
//!   autoloading, configuration locked. The classifier's lists of what
//!   reaches outside are then not the only guard. The user's own writes
//!   keep DuckDB's defaults (`COPY ... TO` a file, say).
//! - **Row limit, on the engine:** each query of a read is executed as a
//!   stream (`duckdb_execute_prepared_streaming`); Quarry reads at most the
//!   limit plus one row, then drops the result, which stops the query. A
//!   script the splitter can't cut runs whole, without result rows.
//! - **Timeout:** there is no server; at the deadline Quarry calls DuckDB's
//!   `interrupt()` on the connection, which stops the running statement.
//! - **Cost:** `EXPLAIN` plans carry estimated cardinalities, not costs.

use std::borrow::Cow;
use std::ops::ControlFlow;

use futures::FutureExt;
use futures::future::BoxFuture;
use sqlparser::ast::{ObjectName, Statement, TableFactor, Visit, Visitor};
use sqlparser::dialect::{Dialect, DuckDbDialect};

use super::{Capabilities, ConnectArgs, Driver, EngineError, Session, Support};
use crate::classify::{self, DUCKDB_DANGEROUS_FUNCTIONS, StatementKind};
use crate::workspace::{ConnectionFile, Engine};

/// The DuckDB [`Driver`].
#[derive(Debug, Clone, Copy, Default)]
pub struct DuckDb;

/// `PRAGMA`s that only read (DuckDB's introspection pragmas); every other
/// one is `unknown`.
const READ_PRAGMAS: &[&str] = &[
    "table_info",
    "show",
    "show_tables",
    "show_tables_expanded",
    "show_databases",
    "database_list",
    "database_size",
    "storage_info",
    "metadata_info",
    "version",
    "platform",
    "functions",
    "collations",
    "user_agent",
];

/// File extensions that make a two-part table name (`data.csv`) look like
/// a file DuckDB would scan.
const FILE_EXTENSIONS: &[&str] = &[
    "csv", "tsv", "txt", "parquet", "json", "jsonl", "ndjson", "gz", "zst", "xlsx", "arrow", "db",
    "duckdb", "sqlite", "avro",
];

impl Driver for DuckDb {
    fn engine(&self) -> Engine {
        Engine::Duckdb
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            read_only_session: Support::Yes,
            statement_timeout: Support::Yes,
            server_row_limit: Support::Yes,
            cost_estimate: Support::No,
            branches: Support::No,
        }
    }

    fn dialect(&self) -> Box<dyn Dialect> {
        Box::new(DuckDbDialect {})
    }

    fn dangerous_functions(&self) -> &'static [&'static str] {
        DUCKDB_DANGEROUS_FUNCTIONS
    }

    fn statement_kind(&self, statement: &Statement) -> StatementKind {
        match statement {
            // `TO` writes a file, `FROM` reads one.
            Statement::Copy { .. }
            | Statement::CreateSecret { .. }
            | Statement::DropSecret { .. }
            | Statement::AttachDuckDBDatabase { .. }
            | Statement::DetachDuckDBDatabase { .. }
            | Statement::Install { .. }
            | Statement::Load { .. } => StatementKind::Unknown,
            Statement::Pragma { name, .. } => {
                let name = name.to_string().to_ascii_lowercase();
                let name = name.rsplit('.').next().unwrap_or_default();
                if READ_PRAGMAS.contains(&name) {
                    StatementKind::Read
                } else {
                    StatementKind::Unknown
                }
            }
            _ if scans_files(statement) => StatementKind::Unknown,
            _ => classify::statement_kind(statement),
        }
    }

    fn normalize<'a>(&self, sql: &'a str) -> Cow<'a, str> {
        Cow::Borrowed(sql)
    }

    fn needs_password(&self) -> bool {
        false
    }

    fn check(&self, file: &ConnectionFile) -> Result<(), String> {
        if file.path.as_deref().is_none_or(str::is_empty) {
            return Err("a DuckDB connection needs `path` (a file, or `:memory:`)".to_owned());
        }
        if file.host.is_some()
            || file.port.is_some()
            || file.database.is_some()
            || file.user.is_some()
            || file.sslmode.is_some()
            || file.neon.is_some()
        {
            return Err("a DuckDB connection takes only `path` and `tags`".to_owned());
        }
        Ok(())
    }

    fn connect<'a>(
        &'a self,
        args: ConnectArgs<'a>,
    ) -> BoxFuture<'a, Result<Box<dyn Session>, EngineError>> {
        async move {
            let path = args
                .workspace
                .file_path(args.connection)
                .ok_or_else(|| args.config("a DuckDB connection needs `path`"))?;
            imp::connect(path, args.read_only, args.sandboxed, &args.connection.name).await
        }
        .boxed()
    }
}

/// Whether `statement` reads a table named by a path or URL (DuckDB's
/// replacement scans: `FROM 'data.csv'`, `FROM "https://x/y.parquet"`,
/// `FROM data.csv`).
pub fn scans_files(statement: &Statement) -> bool {
    struct Scans(bool);
    impl Scans {
        fn check(&mut self, name: &ObjectName) {
            let parts: Vec<String> = name.0.iter().map(|p| p.to_string()).collect();
            let quoted_path = parts.iter().any(|p| {
                (p.starts_with('"') || p.starts_with('\'') || p.starts_with('`'))
                    && p.contains(['.', '/', '\\', ':', '*', '?'])
            });
            let extension = parts.len() > 1
                && parts.last().is_some_and(|last| {
                    let last = last.trim_matches(['"', '\'', '`']).to_ascii_lowercase();
                    FILE_EXTENSIONS.contains(&last.as_str())
                });
            if quoted_path || extension {
                self.0 = true;
            }
        }
    }
    impl Visitor for Scans {
        type Break = ();
        fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
            if let TableFactor::Table {
                name, args: None, ..
            } = factor
            {
                self.check(name);
            }
            ControlFlow::Continue(())
        }
    }
    let mut scans = Scans(false);
    let _ = statement.visit(&mut scans);
    scans.0
}

#[cfg(not(feature = "duckdb"))]
mod imp {
    use super::{EngineError, Session};

    pub(super) async fn connect(
        _path: std::path::PathBuf,
        _read_only: bool,
        _sandboxed: bool,
        connection: &str,
    ) -> Result<Box<dyn Session>, EngineError> {
        Err(EngineError::Config {
            connection: connection.to_owned(),
            message: "this build of Quarry has no DuckDB engine: rebuild with `--features duckdb`"
                .to_owned(),
        })
    }
}

#[cfg(feature = "duckdb")]
mod imp {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use duckdb::arrow::array::{Array, AsArray};
    use duckdb::arrow::datatypes::{self as dt, DataType};
    use duckdb::arrow::util::display::{ArrayFormatter, FormatOptions};
    use duckdb::{AccessMode, Config, Connection, InterruptHandle};
    use futures::FutureExt;
    use futures::future::BoxFuture;
    use serde_json::Value;
    use sqlparser::ast::Statement;

    use crate::engine::{
        EngineError, Interrupt, Plan, ResultColumn, ResultSet, RunOutput, Session, float,
        read_pieces,
    };
    use crate::schema::{self, ColumnInfo, ForeignKeyInfo, IndexInfo, TableInfo};
    use crate::workspace::Engine;

    pub(super) async fn connect(
        path: PathBuf,
        read_only: bool,
        sandboxed: bool,
        connection: &str,
    ) -> Result<Box<dyn Session>, EngineError> {
        let connection = connection.to_owned();
        let conn = tokio::task::spawn_blocking(move || open(&path, read_only, sandboxed))
            .await
            .map_err(|e| EngineError::Database(format!("the DuckDB worker failed: {e}")))?
            .map_err(|e| EngineError::Connect {
                connection,
                message: e.to_string(),
            })?;
        let interrupt = conn.interrupt_handle();
        Ok(Box::new(DuckSession {
            conn: Some(conn),
            interrupt,
        }) as Box<dyn Session>)
    }

    fn open(
        path: &std::path::Path,
        read_only: bool,
        sandboxed: bool,
    ) -> duckdb::Result<Connection> {
        let memory = path.as_os_str() == ":memory:";
        let mut config = Config::default();
        if !memory {
            config = config.access_mode(if read_only {
                AccessMode::ReadOnly
            } else {
                AccessMode::ReadWrite
            })?;
        }
        // Reads, and agents' writes: nothing outside the database, and no
        // statement can turn it back on.
        if read_only || sandboxed {
            config = config
                .enable_external_access(false)?
                .enable_autoload_extension(false)?
                .with("autoinstall_known_extensions", "false")?
                .with("lock_configuration", "true")?;
        }
        if memory {
            Connection::open_in_memory_with_flags(config)
        } else {
            Connection::open_with_flags(path, config)
        }
    }

    struct DuckSession {
        /// `None` while a worker thread has it, and for good once a
        /// timed-out worker kept it.
        conn: Option<Connection>,
        interrupt: Arc<InterruptHandle>,
    }

    impl DuckSession {
        /// Runs `f` on the connection on a blocking thread. If the caller
        /// stops waiting (the deadline), the thread keeps the connection
        /// until the interrupt stops the statement, then drops it.
        async fn blocking<T: Send + 'static>(
            &mut self,
            f: impl FnOnce(&Connection) -> Result<T, EngineError> + Send + 'static,
        ) -> Result<T, EngineError> {
            let conn = self.conn.take().ok_or_else(|| {
                EngineError::Database("the DuckDB connection is gone after a timeout".to_owned())
            })?;
            let (conn, result) = tokio::task::spawn_blocking(move || {
                let result = f(&conn);
                (conn, result)
            })
            .await
            .map_err(|e| EngineError::Database(format!("the DuckDB worker failed: {e}")))?;
            self.conn = Some(conn);
            result
        }
    }

    fn db_error(e: duckdb::Error) -> EngineError {
        let message = e.to_string();
        if message.contains("Interrupt") {
            // `deadline_result` turns this into a timeout at the deadline.
            EngineError::Database(format!("the statement was interrupted: {message}"))
        } else {
            EngineError::Database(message)
        }
    }

    impl Session for DuckSession {
        fn server_version(&mut self) -> BoxFuture<'_, Result<String, EngineError>> {
            self.blocking(|conn| {
                conn.query_row("SELECT version()", [], |r| r.get::<_, String>(0))
                    .map(|v| format!("DuckDB {v}"))
                    .map_err(db_error)
            })
            .boxed()
        }

        fn run<'a>(
            &'a mut self,
            sql: &'a str,
            _read_only: bool,
            row_limit: u32,
        ) -> BoxFuture<'a, Result<RunOutput, EngineError>> {
            let sql = sql.to_owned();
            self.blocking(move |conn| run(conn, &sql, row_limit))
                .boxed()
        }

        fn describe<'a>(
            &'a mut self,
            filter: &'a schema::Filter,
        ) -> BoxFuture<'a, Result<Vec<TableInfo>, EngineError>> {
            let filter = filter.clone();
            self.blocking(move |conn| describe(conn, &filter)).boxed()
        }

        fn explain<'a>(
            &'a mut self,
            statement: &'a str,
        ) -> BoxFuture<'a, Result<Plan, EngineError>> {
            let statement = statement.to_owned();
            self.blocking(move |conn| explain(conn, &statement)).boxed()
        }

        /// A timer that interrupts the connection at the deadline, unless
        /// the returned guard was dropped first.
        fn arm_interrupt(
            &mut self,
            timeout: Duration,
        ) -> BoxFuture<'_, Result<Option<Interrupt>, EngineError>> {
            let stop = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&stop);
            let handle = Arc::clone(&self.interrupt);
            tokio::spawn(async move {
                tokio::time::sleep(timeout).await;
                if !flag.load(Ordering::Relaxed) {
                    handle.interrupt();
                }
            });
            async move { Ok(Some(Interrupt(stop))) }.boxed()
        }

        fn cancel(&mut self) -> BoxFuture<'_, ()> {
            self.interrupt.interrupt();
            async {}.boxed()
        }

        fn close(self: Box<Self>) -> BoxFuture<'static, ()> {
            async move {
                if let Some(conn) = self.conn {
                    let _ = tokio::task::spawn_blocking(move || drop(conn)).await;
                }
            }
            .boxed()
        }
    }

    /// Whether a statement hands back rows: queries, introspection, and
    /// writes with `RETURNING`.
    fn returns_rows(statement: &Statement) -> bool {
        match statement {
            Statement::Insert(i) => i.returning.is_some(),
            Statement::Update(u) => u.returning.is_some(),
            Statement::Delete(d) => d.returning.is_some(),
            Statement::Query(_)
            | Statement::Explain { .. }
            | Statement::ExplainTable { .. }
            | Statement::Pragma { .. } => true,
            other => other.to_string().to_ascii_uppercase().starts_with("SHOW"),
        }
    }

    fn run(conn: &Connection, sql: &str, row_limit: u32) -> Result<RunOutput, EngineError> {
        let mut out = RunOutput::empty();
        let Some(pieces) = read_pieces(Engine::Duckdb, sql) else {
            // The splitter and the parser disagree: run it whole.
            conn.execute_batch(sql).map_err(db_error)?;
            return Ok(out);
        };
        for piece in &pieces {
            let statement = crate::classify::parse(Engine::Duckdb, piece.text)
                .ok()
                .and_then(|mut s| s.pop());
            let rows = piece.query || statement.as_ref().is_some_and(returns_rows);
            let mut stmt = conn.prepare(piece.text).map_err(db_error)?;
            if !rows {
                let changed = stmt.execute([]).map_err(db_error)?;
                out.rows_affected += u64::try_from(changed).unwrap_or(u64::MAX);
                continue;
            }
            let left = u64::from(row_limit).saturating_sub(out.row_count);
            let (set, count, truncated) = stream(&mut stmt, left)?;
            out.row_count += count;
            out.result_sets.push(set);
            if truncated {
                // The rest of the script doesn't run.
                out.truncated = true;
                return Ok(out);
            }
        }
        Ok(out)
    }

    /// Streams `stmt`'s rows, keeping at most `left`; reading one more
    /// reports `truncated`, and dropping the stream stops the query.
    fn stream(
        stmt: &mut duckdb::Statement<'_>,
        left: u64,
    ) -> Result<(ResultSet, u64, bool), EngineError> {
        let mut batches = stmt.stream_arrow([]).map_err(db_error)?;
        let schema = batches.get_schema();
        let columns: Vec<ResultColumn> = schema
            .fields()
            .iter()
            .map(|f| ResultColumn {
                name: f.name().clone(),
                data_type: type_name(f.data_type()),
            })
            .collect();
        let mut rows: Vec<Vec<Value>> = Vec::new();
        let mut truncated = false;
        'batches: for batch in batches.by_ref() {
            let batch = batch.map_err(db_error)?;
            let formatters: Vec<Option<ArrayFormatter<'_>>> = batch
                .columns()
                .iter()
                .map(|c| ArrayFormatter::try_new(c.as_ref(), &FormatOptions::default()).ok())
                .collect();
            for row in 0..batch.num_rows() {
                if rows.len() as u64 >= left {
                    truncated = true;
                    break 'batches;
                }
                rows.push(
                    batch
                        .columns()
                        .iter()
                        .zip(&formatters)
                        .map(|(c, f)| value(c.as_ref(), f.as_ref(), row))
                        .collect(),
                );
            }
        }
        let count = rows.len() as u64;
        Ok((ResultSet { columns, rows }, count, truncated))
    }

    /// One cell as JSON: numbers, strings, booleans, null; BLOBs become
    /// `"<N bytes>"`; the rest (decimals, dates, lists, ...) DuckDB's text.
    fn value(array: &dyn Array, formatter: Option<&ArrayFormatter<'_>>, row: usize) -> Value {
        if array.is_null(row) {
            return Value::Null;
        }
        match array.data_type() {
            DataType::Boolean => Value::Bool(array.as_boolean().value(row)),
            DataType::Int8 => array.as_primitive::<dt::Int8Type>().value(row).into(),
            DataType::Int16 => array.as_primitive::<dt::Int16Type>().value(row).into(),
            DataType::Int32 => array.as_primitive::<dt::Int32Type>().value(row).into(),
            DataType::Int64 => array.as_primitive::<dt::Int64Type>().value(row).into(),
            DataType::UInt8 => array.as_primitive::<dt::UInt8Type>().value(row).into(),
            DataType::UInt16 => array.as_primitive::<dt::UInt16Type>().value(row).into(),
            DataType::UInt32 => array.as_primitive::<dt::UInt32Type>().value(row).into(),
            DataType::UInt64 => array.as_primitive::<dt::UInt64Type>().value(row).into(),
            DataType::Float32 => float(f64::from(
                array.as_primitive::<dt::Float32Type>().value(row),
            )),
            DataType::Float64 => float(array.as_primitive::<dt::Float64Type>().value(row)),
            DataType::Utf8 => Value::String(array.as_string::<i32>().value(row).to_owned()),
            DataType::LargeUtf8 => Value::String(array.as_string::<i64>().value(row).to_owned()),
            DataType::Utf8View => Value::String(array.as_string_view().value(row).to_owned()),
            DataType::Binary => Value::String(format!(
                "<{} bytes>",
                array.as_binary::<i32>().value(row).len()
            )),
            DataType::LargeBinary => Value::String(format!(
                "<{} bytes>",
                array.as_binary::<i64>().value(row).len()
            )),
            _ => formatter.map_or(Value::Null, |f| Value::String(f.value(row).to_string())),
        }
    }

    /// DuckDB's name for an Arrow type, where there is one.
    fn type_name(t: &DataType) -> String {
        match t {
            DataType::Boolean => "BOOLEAN".into(),
            DataType::Int8 => "TINYINT".into(),
            DataType::Int16 => "SMALLINT".into(),
            DataType::Int32 => "INTEGER".into(),
            DataType::Int64 => "BIGINT".into(),
            DataType::UInt8 => "UTINYINT".into(),
            DataType::UInt16 => "USMALLINT".into(),
            DataType::UInt32 => "UINTEGER".into(),
            DataType::UInt64 => "UBIGINT".into(),
            DataType::Float32 => "FLOAT".into(),
            DataType::Float64 => "DOUBLE".into(),
            DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => "VARCHAR".into(),
            DataType::Binary | DataType::LargeBinary | DataType::BinaryView => "BLOB".into(),
            DataType::Date32 | DataType::Date64 => "DATE".into(),
            DataType::Time32(_) | DataType::Time64(_) => "TIME".into(),
            DataType::Timestamp(_, None) => "TIMESTAMP".into(),
            DataType::Timestamp(_, Some(_)) => "TIMESTAMP WITH TIME ZONE".into(),
            DataType::Interval(_) => "INTERVAL".into(),
            DataType::Decimal128(p, s) | DataType::Decimal256(p, s) => format!("DECIMAL({p},{s})"),
            other => other.to_string(),
        }
    }

    fn explain(conn: &Connection, statement: &str) -> Result<Plan, EngineError> {
        let rows = |sql: &str| -> Result<Vec<String>, EngineError> {
            let mut stmt = conn.prepare(sql).map_err(db_error)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(1))
                .map_err(db_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(db_error)?;
            Ok(rows)
        };
        let text = rows(&format!("EXPLAIN {statement}"))?.join("\n");
        let plan = rows(&format!("EXPLAIN (FORMAT JSON) {statement}"))
            .ok()
            .and_then(|r| r.into_iter().next())
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_else(|| Value::String(text.clone()));
        Ok(Plan { plan, text })
    }

    /// The schema of the database itself (not attached ones), from
    /// `duckdb_tables()`, `duckdb_views()`, `duckdb_columns()`,
    /// `duckdb_indexes()` and `duckdb_constraints()`.
    fn describe(conn: &Connection, filter: &schema::Filter) -> Result<Vec<TableInfo>, EngineError> {
        let strings = |sql: &str, n: usize| -> Result<Vec<Vec<Option<String>>>, EngineError> {
            let mut stmt = conn.prepare(sql).map_err(db_error)?;
            stmt.query_map([], |r| {
                (0..n)
                    .map(|i| r.get::<_, Option<String>>(i))
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(db_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_error)
        };
        let here = "database_name = current_database() AND NOT internal";
        let tables = strings(
            &format!(
                "SELECT schema_name, table_name, 'table' FROM duckdb_tables() WHERE {here} \
                 UNION ALL \
                 SELECT schema_name, view_name, 'view' FROM duckdb_views() WHERE {here} \
                 ORDER BY 1, 2"
            ),
            3,
        )?;
        let columns = strings(
            &format!(
                "SELECT schema_name, table_name, column_name, data_type, \
                        CAST(is_nullable AS VARCHAR), column_default \
                 FROM duckdb_columns() WHERE {here} \
                 ORDER BY schema_name, table_name, column_index"
            ),
            6,
        )?;
        let constraints = strings(
            "SELECT schema_name, table_name, constraint_type, constraint_name, \
                    array_to_string(constraint_column_names, chr(31)), referenced_table, \
                    array_to_string(referenced_column_names, chr(31)) \
             FROM duckdb_constraints() WHERE database_name = current_database() \
               AND constraint_type IN ('PRIMARY KEY', 'UNIQUE', 'FOREIGN KEY') \
             ORDER BY schema_name, table_name, constraint_index",
            7,
        )?;
        let indexes = strings(
            "SELECT schema_name, table_name, index_name, CAST(is_unique AS VARCHAR), \
                    CAST(expressions AS VARCHAR) \
             FROM duckdb_indexes() WHERE database_name = current_database() \
             ORDER BY schema_name, table_name, index_name",
            5,
        )?;
        let text =
            |row: &[Option<String>], i: usize| row.get(i).cloned().flatten().unwrap_or_default();
        let list = |s: String| -> Vec<String> {
            s.split('\u{1f}')
                .filter(|c| !c.is_empty())
                .map(str::to_owned)
                .collect()
        };
        let mut out = Vec::new();
        for t in tables {
            let (schema, name, kind) = (text(&t, 0), text(&t, 1), text(&t, 2));
            if !filter.keeps(Some(&schema), &name) {
                continue;
            }
            let same = |row: &[Option<String>]| text(row, 0) == schema && text(row, 1) == name;
            let mut table_indexes: Vec<IndexInfo> = Vec::new();
            let mut foreign_keys = Vec::new();
            let mut pk: Vec<String> = Vec::new();
            for c in constraints.iter().filter(|r| same(r)) {
                let columns = list(text(c, 4));
                match text(c, 2).as_str() {
                    "FOREIGN KEY" => foreign_keys.push(ForeignKeyInfo {
                        name: c.get(3).cloned().flatten(),
                        columns,
                        references_schema: None,
                        references_table: text(c, 5),
                        references_columns: list(text(c, 6)),
                    }),
                    kind => {
                        let primary = kind == "PRIMARY KEY";
                        if primary {
                            pk.clone_from(&columns);
                        }
                        table_indexes.push(IndexInfo {
                            name: c
                                .get(3)
                                .cloned()
                                .flatten()
                                .unwrap_or_else(|| kind.to_lowercase()),
                            columns,
                            unique: true,
                            primary,
                        });
                    }
                }
            }
            for i in indexes.iter().filter(|r| same(r)) {
                let expressions = text(i, 4);
                table_indexes.push(IndexInfo {
                    name: text(i, 2),
                    columns: expressions
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .split(", ")
                        .filter(|c| !c.is_empty())
                        .map(|c| c.trim_matches(['\'', '"']).to_owned())
                        .collect(),
                    unique: text(i, 3) == "true",
                    primary: false,
                });
            }
            let columns = columns
                .iter()
                .filter(|r| same(r))
                .map(|c| ColumnInfo {
                    name: text(c, 2),
                    data_type: text(c, 3),
                    nullable: text(c, 4) == "true",
                    default: c.get(5).cloned().flatten(),
                    primary_key: pk.contains(&text(c, 2)),
                })
                .collect();
            out.push(TableInfo {
                schema: Some(schema),
                name,
                kind,
                columns,
                indexes: table_indexes,
                foreign_keys,
            });
        }
        Ok(out)
    }
}
