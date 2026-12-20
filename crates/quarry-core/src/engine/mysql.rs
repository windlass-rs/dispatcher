//! MySQL (5.7 and later; 8.0+ recommended) and MariaDB (10.3 and later),
//! over sqlx's `mysql` driver with rustls.
//!
//! - **Classification:** sqlparser's MySQL dialect. MySQL's executable
//!   comments (`/*! ... */`) are read as code; MariaDB's (`/*M! ... */`)
//!   too. `SELECT ... INTO` (`OUTFILE`, `DUMPFILE`, variables) and `LOAD
//!   DATA` are `unknown`, as are the functions in
//!   [`MYSQL_DANGEROUS_FUNCTIONS`] (`SLEEP`, `BENCHMARK`, `LOAD_FILE`,
//!   `GET_LOCK`, ...).
//! - **The session's SQL mode** drops the modes that change how a script
//!   is tokenized (`NO_BACKSLASH_ESCAPES`, `ANSI_QUOTES` and the combined
//!   modes that include it), so the server reads strings, quoted names and
//!   statement boundaries the way the classifier did.
//! - **Read-only:** the session is `SET SESSION TRANSACTION READ ONLY`
//!   (MySQL 5.6.5+, MariaDB 10.0+) and a read script runs inside `START
//!   TRANSACTION READ ONLY` ... `ROLLBACK`. Writes and DDL fail with error
//!   1792.
//! - **Timeout:** `max_execution_time` (MySQL; milliseconds, and only for
//!   `SELECT`) or `max_statement_time` (MariaDB; every statement) on the
//!   session. At the client-side deadline Quarry kills the connection
//!   (`KILL <id>` from a second connection), so writes stop too.
//! - **Row limit, partly on the server:** there are no server-side cursors
//!   through sqlx, so each statement of a read script runs with `SET
//!   SESSION sql_select_limit = <rows left + 1>`. The server then stops at
//!   the limit for every top-level `SELECT`, `TABLE` and `VALUES` that has
//!   no `LIMIT` of its own. A statement with its own, larger `LIMIT` (and a
//!   write script's rows) is read from the stream: Quarry stops reading at
//!   the limit and, unless the statement ended right there, kills the
//!   connection. The server may have produced what fits in the network
//!   buffers by then; it stops at the kill, not at the limit.
//! - **Cost:** `EXPLAIN FORMAT=JSON` carries `query_cost` (MySQL) or
//!   per-table costs (MariaDB).

use std::borrow::Cow;
use std::ops::ControlFlow;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt};
use serde_json::{Map, Value};
use sqlparser::ast::{Query, SetExpr, Statement, Visit, Visitor};
use sqlparser::dialect::{Dialect, MySqlDialect};
use sqlx::mysql::{
    MySqlConnectOptions, MySqlConnection, MySqlDatabaseError, MySqlQueryResult, MySqlRow,
    MySqlSslMode,
};
use sqlx::{
    AssertSqlSafe, Column, ConnectOptions, Connection as _, Either, Executor, Row, TypeInfo,
    ValueRef,
};

use super::{
    Capabilities, ConnectArgs, Driver, EngineError, Piece, Plan, RunOutput, Session, Support,
    check_server, collect, db_error, empty_result, float, millis, read_pieces, sql_str,
};
use crate::classify::{self, MYSQL_DANGEROUS_FUNCTIONS, StatementKind};
use crate::schema::{self, TableInfo};
use crate::workspace::{ConnectionFile, Engine};

/// The MySQL/MariaDB [`Driver`].
#[derive(Debug, Clone, Copy, Default)]
pub struct MySql;

/// MySQL's own `sslmode` names, besides Postgres' ([`super::SSL_MODES`]).
pub const MYSQL_SSL_MODES: &[&str] = &[
    "disabled",
    "preferred",
    "required",
    "verify_ca",
    "verify_identity",
];

/// SQL modes that change how the server tokenizes a script: dropped from
/// the session so it agrees with the classifier. The combined modes
/// (`ANSI`, `ORACLE`, ...) include `ANSI_QUOTES`.
const UNSAFE_SQL_MODES: &[&str] = &[
    "NO_BACKSLASH_ESCAPES",
    "ANSI_QUOTES",
    "ANSI",
    "DB2",
    "MAXDB",
    "MSSQL",
    "ORACLE",
    "POSTGRESQL",
];

/// How long a statement cut at the row limit gets to finish on its own
/// before Quarry kills the connection.
const DRAIN: Duration = Duration::from_millis(500);

/// How long killing a connection may take.
const KILL_TIMEOUT: Duration = Duration::from_secs(5);

/// MySQL error numbers for "the server's statement timeout stopped it":
/// `ER_QUERY_TIMEOUT` (MySQL) and `ER_STATEMENT_TIMEOUT` (MariaDB).
const TIMEOUT_ERRORS: &[u16] = &[3024, 1969];

impl Driver for MySql {
    fn engine(&self) -> Engine {
        Engine::Mysql
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            read_only_session: Support::Yes,
            statement_timeout: Support::Yes,
            server_row_limit: Support::Partial,
            cost_estimate: Support::Partial,
            branches: Support::No,
        }
    }

    fn dialect(&self) -> Box<dyn Dialect> {
        Box::new(MySqlDialect {})
    }

    fn dangerous_functions(&self) -> &'static [&'static str] {
        MYSQL_DANGEROUS_FUNCTIONS
    }

    fn statement_kind(&self, statement: &Statement) -> StatementKind {
        match statement {
            // Reads a file on the server (or the client's, with LOCAL).
            Statement::LoadData { .. } => StatementKind::Unknown,
            // `INTO OUTFILE`/`DUMPFILE` writes a file on the server, `INTO
            // @var` sets a variable; MySQL has no `SELECT INTO table`.
            _ if selects_into(statement) => StatementKind::Unknown,
            // A table stored on another server (`ENGINE=FEDERATED
            // CONNECTION='mysql://...'`, MariaDB's CONNECT engine) or in a
            // directory of the server's file system (`DATA DIRECTORY`).
            Statement::CreateTable(table) if reaches_outside(&table.table_options) => {
                StatementKind::Unknown
            }
            _ => classify::statement_kind(statement),
        }
    }

    /// MariaDB runs `/*M! ... */` like MySQL runs `/*! ... */`; the
    /// tokenizer reads the latter as code. Same length, so offsets hold.
    fn normalize<'a>(&self, sql: &'a str) -> Cow<'a, str> {
        if sql.contains("/*M!") {
            Cow::Owned(sql.replace("/*M!", " /*!"))
        } else {
            Cow::Borrowed(sql)
        }
    }

    fn needs_password(&self) -> bool {
        true
    }

    fn check(&self, file: &ConnectionFile) -> Result<(), String> {
        if file.neon.is_some() {
            return Err("`[neon]` is for Postgres connections to Neon".to_owned());
        }
        check_server(file, "MySQL", MYSQL_SSL_MODES)
    }

    fn connect<'a>(
        &'a self,
        args: ConnectArgs<'a>,
    ) -> BoxFuture<'a, Result<Box<dyn Session>, EngineError>> {
        async move {
            let file = &args.connection.file;
            // The server's own SQL mode and time zone, not sqlx's.
            let mut options = MySqlConnectOptions::new()
                .pipes_as_concat(false)
                .no_engine_substitution(false)
                .timezone(None);
            if let Some(host) = &file.host {
                options = options.host(host);
            }
            if let Some(port) = file.port {
                options = options.port(port);
            }
            if let Some(db) = &file.database {
                options = options.database(db);
            }
            if let Some(user) = &file.user {
                options = options.username(user);
            }
            if let Some(password) = args.password {
                options = options.password(password.expose());
            }
            if let Some(mode) = &file.sslmode {
                let mode = ssl_mode(mode)
                    .ok_or_else(|| args.config(format!("unknown sslmode {mode:?}")))?;
                options = options.ssl_mode(mode);
            }
            let mut conn = options.connect().await.map_err(|e| args.fail(e))?;
            let (version, id, sql_mode): (String, u64, String) = sqlx::query_as(
                "SELECT VERSION(), CONNECTION_ID(), CAST(@@SESSION.sql_mode AS CHAR)",
            )
            .fetch_one(&mut conn)
            .await
            .map_err(|e| args.fail(e))?;
            let mariadb = version.contains("MariaDB");
            let timeout_ms = millis(args.limits.timeout);
            let timeout = if mariadb {
                // Seconds, at most a year.
                let secs = (timeout_ms as f64 / 1000.0).min(31_536_000.0);
                format!("max_statement_time = {secs:.3}")
            } else {
                format!(
                    "max_execution_time = {}",
                    timeout_ms.min(u64::from(u32::MAX))
                )
            };
            conn.execute(sql_str(&format!(
                "SET SESSION sql_mode = '{}', SESSION {timeout}",
                safe_sql_mode(&sql_mode)
            )))
            .await
            .map_err(|e| args.fail(e))?;
            if args.read_only {
                conn.execute("SET SESSION TRANSACTION READ ONLY")
                    .await
                    .map_err(|e| args.fail(e))?;
            }
            Ok(Box::new(MySqlSession {
                conn,
                options,
                id,
                version,
                mariadb,
                timeout_ms,
            }) as Box<dyn Session>)
        }
        .boxed()
    }
}

/// A connection file's `sslmode` as sqlx's mode: Postgres' names or
/// MySQL's. `allow` is `preferred` (MySQL has no "plain first").
fn ssl_mode(mode: &str) -> Option<MySqlSslMode> {
    Some(match mode.to_ascii_lowercase().as_str() {
        "disable" | "disabled" => MySqlSslMode::Disabled,
        "allow" | "prefer" | "preferred" => MySqlSslMode::Preferred,
        "require" | "required" => MySqlSslMode::Required,
        "verify-ca" | "verify_ca" => MySqlSslMode::VerifyCa,
        "verify-full" | "verify_identity" => MySqlSslMode::VerifyIdentity,
        _ => return None,
    })
}

/// `mode` without [`UNSAFE_SQL_MODES`]; only letters, digits, `_` and `,`.
fn safe_sql_mode(mode: &str) -> String {
    mode.split(',')
        .map(str::trim)
        .filter(|m| !m.is_empty() && !UNSAFE_SQL_MODES.contains(&m.to_ascii_uppercase().as_str()))
        .filter(|m| m.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .collect::<Vec<_>>()
        .join(",")
}

/// Whether `CREATE TABLE` options put the table on another server or
/// at a path on the server: `CONNECTION`, `ENGINE=FEDERATED`,
/// `ENGINE=CONNECT` (with its `FILE_NAME`), `DATA DIRECTORY`, `INDEX
/// DIRECTORY`. Matched on the options' text, so a lookalike (say, a
/// comment naming them) is unknown too: the safe direction.
fn reaches_outside(options: &sqlparser::ast::CreateTableOptions) -> bool {
    let text = options.to_string().to_ascii_uppercase();
    ["CONNECT", "FEDERATED", "DIRECTORY", "FILE_NAME"]
        .iter()
        .any(|word| text.contains(word))
}

/// Whether a query in `statement` has an `INTO` clause.
fn selects_into(statement: &Statement) -> bool {
    struct Into;
    impl Visitor for Into {
        type Break = ();
        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
            if set_expr_into(&query.body) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    fn set_expr_into(body: &SetExpr) -> bool {
        match body {
            SetExpr::Select(select) => select.into.is_some(),
            SetExpr::SetOperation { left, right, .. } => {
                set_expr_into(left) || set_expr_into(right)
            }
            _ => false,
        }
    }
    statement.visit(&mut Into).is_break()
}

struct MySqlSession {
    conn: MySqlConnection,
    /// To open the second connection that kills this one.
    options: MySqlConnectOptions,
    /// `CONNECTION_ID()`.
    id: u64,
    version: String,
    mariadb: bool,
    timeout_ms: u64,
}

impl Session for MySqlSession {
    fn server_version(&mut self) -> BoxFuture<'_, Result<String, EngineError>> {
        let version = if self.mariadb {
            self.version.clone()
        } else {
            format!("MySQL {}", self.version)
        };
        async move { Ok(version) }.boxed()
    }

    fn run<'a>(
        &'a mut self,
        sql: &'a str,
        read_only: bool,
        row_limit: u32,
    ) -> BoxFuture<'a, Result<RunOutput, EngineError>> {
        async move {
            let error = timeout_error(self.timeout_ms);
            let conn = &mut self.conn;
            if !read_only {
                let out = {
                    let mut stream =
                        sqlx::raw_sql(AssertSqlSafe(sql.to_owned())).fetch_many(&mut *conn);
                    collect(&mut stream, row_limit, mysql_row, affected, &error).await?
                };
                if out.truncated {
                    // The rest of the script must not run.
                    kill(&self.options, self.id).await;
                }
                return Ok(out);
            }
            conn.execute("START TRANSACTION READ ONLY")
                .await
                .map_err(&error)?;
            // Executable comments may hide a `;`: run those scripts whole.
            let split = if sql.contains("/*!") || sql.contains("/*M!") {
                None
            } else {
                read_pieces(Engine::Mysql, sql)
            };
            let whole = [Piece {
                text: sql,
                query: true,
            }];
            let pieces = split.as_deref().unwrap_or(&whole);
            let mut out = RunOutput::empty();
            for piece in pieces {
                let left = u32::try_from(u64::from(row_limit).saturating_sub(out.row_count))
                    .unwrap_or(u32::MAX);
                // One row past the limit tells `collect` to report
                // truncation.
                conn.execute(sql_str(&format!(
                    "SET SESSION sql_select_limit = {}",
                    u64::from(left) + 1
                )))
                .await
                .map_err(&error)?;
                let (part, finished) = {
                    let mut stream =
                        sqlx::raw_sql(AssertSqlSafe(piece.text.to_owned())).fetch_many(&mut *conn);
                    let part = collect(&mut stream, left, mysql_row, affected, &error).await?;
                    let finished = !part.truncated || (split.is_some() && drain(&mut stream).await);
                    (part, finished)
                };
                out.row_count += part.row_count;
                out.result_sets.extend(part.result_sets);
                if part.truncated {
                    out.truncated = true;
                    if finished {
                        conn.execute("ROLLBACK").await.map_err(&error)?;
                    } else {
                        // Still producing rows (its own LIMIT), or other
                        // statements of the script are queued behind it.
                        kill(&self.options, self.id).await;
                    }
                    return Ok(out);
                }
            }
            conn.execute("ROLLBACK").await.map_err(&error)?;
            if out.result_sets.is_empty()
                && let [piece] = pieces
            {
                out.result_sets = empty_result(conn.prepare(sql_str(piece.text)).await.ok());
            }
            Ok(out)
        }
        .boxed()
    }

    fn describe<'a>(
        &'a mut self,
        filter: &'a schema::Filter,
    ) -> BoxFuture<'a, Result<Vec<TableInfo>, EngineError>> {
        schema::mysql(&mut self.conn, filter).boxed()
    }

    /// `EXPLAIN FORMAT=JSON` for the plan (plain `EXPLAIN` rows where the
    /// server can't), `EXPLAIN FORMAT=TREE` (MySQL 8.0.16+) or the plain
    /// rows as a table for the text. In a read-only transaction, except
    /// for writes, which MySQL won't explain there; rolled back either way.
    fn explain<'a>(&'a mut self, statement: &'a str) -> BoxFuture<'a, Result<Plan, EngineError>> {
        async move {
            let error = timeout_error(self.timeout_ms);
            let conn = &mut self.conn;
            conn.execute("START TRANSACTION READ ONLY")
                .await
                .map_err(&error)?;
            // MySQL refuses to explain a write in a read-only transaction,
            // though EXPLAIN never runs it: such plans are made in a
            // read-write one, rolled back too.
            let rows = match sqlx::raw_sql(AssertSqlSafe(format!("EXPLAIN {statement}")))
                .fetch_all(&mut *conn)
                .await
            {
                Ok(rows) => rows,
                Err(e) if is_read_only_error(&e) => {
                    conn.execute("ROLLBACK").await.map_err(&error)?;
                    conn.execute("START TRANSACTION READ WRITE")
                        .await
                        .map_err(&error)?;
                    sqlx::raw_sql(AssertSqlSafe(format!("EXPLAIN {statement}")))
                        .fetch_all(&mut *conn)
                        .await
                        .map_err(&error)?
                }
                Err(e) => return Err(error(e)),
            };
            let json = first_text(conn, &format!("EXPLAIN FORMAT=JSON {statement}"))
                .await
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
            let tree = if self.mariadb {
                None
            } else {
                first_text(conn, &format!("EXPLAIN FORMAT=TREE {statement}"))
                    .await
                    .ok()
            };
            let plan = json.unwrap_or_else(|| {
                Value::Array(rows.iter().map(|r| Value::Object(object(r))).collect())
            });
            let text = tree.unwrap_or_else(|| table_text(&rows));
            conn.execute("ROLLBACK").await.map_err(&error)?;
            Ok(Plan { plan, text })
        }
        .boxed()
    }

    /// The deadline passed: kill the connection, so the server stops what
    /// `max_execution_time` doesn't cover (writes on MySQL).
    fn cancel(&mut self) -> BoxFuture<'_, ()> {
        async move { kill(&self.options, self.id).await }.boxed()
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, ()> {
        async move {
            let _ = self.conn.close().await;
        }
        .boxed()
    }
}

/// `ER_CANT_EXECUTE_IN_READ_ONLY_TRANSACTION`.
fn is_read_only_error(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(db)
        if db.try_downcast_ref::<MySqlDatabaseError>().is_some_and(|my| my.number() == 1792))
}

fn affected(result: &MySqlQueryResult) -> u64 {
    result.rows_affected()
}

/// [`db_error`], except that the server's statement timeout is
/// [`EngineError::Timeout`].
fn timeout_error(timeout_ms: u64) -> impl Fn(sqlx::Error) -> EngineError {
    move |e| {
        if let sqlx::Error::Database(db) = &e
            && let Some(my) = db.try_downcast_ref::<MySqlDatabaseError>()
            && TIMEOUT_ERRORS.contains(&my.number())
        {
            return EngineError::Timeout(timeout_ms);
        }
        db_error(e)
    }
}

/// Reads what is left of a statement cut at the row limit, for a moment:
/// `true` if it ended there (the server stopped at `sql_select_limit`),
/// `false` if more rows came or it didn't end in time.
async fn drain(
    stream: &mut BoxStream<'_, Result<Either<MySqlQueryResult, MySqlRow>, sqlx::Error>>,
) -> bool {
    let rest = async {
        while let Some(item) = stream.next().await {
            match item {
                Ok(Either::Left(_)) => {}
                Ok(Either::Right(_)) | Err(_) => return false,
            }
        }
        true
    };
    matches!(tokio::time::timeout(DRAIN, rest).await, Ok(true))
}

/// Kills connection `id` from a new one (a user may kill their own
/// connections without privileges). Best effort.
async fn kill(options: &MySqlConnectOptions, id: u64) {
    let attempt = async {
        let Ok(mut conn) = options.connect().await else {
            return;
        };
        let _ = conn.execute(sql_str(&format!("KILL {id}"))).await;
        let _ = conn.close().await;
    };
    let _ = tokio::time::timeout(KILL_TIMEOUT, attempt).await;
}

/// The first column of the first row of `sql`, as text.
async fn first_text(conn: &mut MySqlConnection, sql: &str) -> Result<String, EngineError> {
    let row = sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
        .fetch_one(&mut *conn)
        .await
        .map_err(db_error)?;
    row.try_get_unchecked::<String, _>(0).map_err(db_error)
}

/// A row as a JSON object, by column name.
fn object(row: &MySqlRow) -> Map<String, Value> {
    row.columns()
        .iter()
        .map(|c| c.name().to_owned())
        .zip(mysql_row(row))
        .collect()
}

/// Plain `EXPLAIN` rows as an aligned table.
fn table_text(rows: &[MySqlRow]) -> String {
    let Some(first) = rows.first() else {
        return String::new();
    };
    let header: Vec<String> = first
        .columns()
        .iter()
        .map(|c| c.name().to_owned())
        .collect();
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            mysql_row(row)
                .into_iter()
                .map(|v| match v {
                    Value::Null => "NULL".to_owned(),
                    Value::String(s) => s,
                    other => other.to_string(),
                })
                .collect()
        })
        .collect();
    let widths: Vec<usize> = (0..header.len())
        .map(|i| {
            cells
                .iter()
                .map(|r| r.get(i).map_or(0, |c| c.chars().count()))
                .chain([header[i].chars().count()])
                .max()
                .unwrap_or(0)
        })
        .collect();
    let line = |values: &[String]| {
        values
            .iter()
            .zip(&widths)
            .map(|(v, w)| format!("{v:<w$}"))
            .collect::<Vec<_>>()
            .join(" | ")
            .trim_end()
            .to_owned()
    };
    let mut out = vec![line(&header)];
    out.push(
        widths
            .iter()
            .map(|w| "-".repeat(*w))
            .collect::<Vec<_>>()
            .join("-+-"),
    );
    out.extend(cells.iter().map(|r| line(r)));
    out.join("\n")
}

/// A text-protocol row as JSON: integers and floats as numbers, `JSON`
/// parsed, `DECIMAL` and dates as strings, binary values as text when they
/// are UTF-8 and `"<N bytes>"` otherwise.
fn mysql_row(row: &MySqlRow) -> Vec<Value> {
    (0..row.len())
        .map(|i| {
            let Ok(raw) = row.try_get_raw(i) else {
                return Value::Null;
            };
            if raw.is_null() {
                return Value::Null;
            }
            let ty = row.columns()[i].type_info().name().to_owned();
            let text = || row.try_get_unchecked::<String, _>(i).ok();
            match ty.as_str() {
                "BOOLEAN" | "TINYINT" | "SMALLINT" | "MEDIUMINT" | "INT" | "BIGINT" | "YEAR" => {
                    text().map_or(Value::Null, |t| {
                        t.parse::<i64>().map_or(Value::String(t), Value::from)
                    })
                }
                "TINYINT UNSIGNED" | "SMALLINT UNSIGNED" | "MEDIUMINT UNSIGNED"
                | "INT UNSIGNED" | "BIGINT UNSIGNED" => text().map_or(Value::Null, |t| {
                    t.parse::<u64>().map_or(Value::String(t), Value::from)
                }),
                "FLOAT" | "DOUBLE" => text().map_or(Value::Null, |t| {
                    t.parse::<f64>().map_or(Value::String(t), float)
                }),
                "JSON" => text().map_or(Value::Null, |t| {
                    serde_json::from_str(&t).unwrap_or(Value::String(t))
                }),
                "BIT" => row
                    .try_get_unchecked::<Vec<u8>, _>(i)
                    .map_or(Value::Null, |b| {
                        if b.len() <= 8 {
                            Value::from(b.iter().fold(0u64, |n, byte| (n << 8) | u64::from(*byte)))
                        } else {
                            Value::String(format!("<{} bytes>", b.len()))
                        }
                    }),
                "BINARY" | "VARBINARY" | "TINYBLOB" | "BLOB" | "MEDIUMBLOB" | "LONGBLOB"
                | "GEOMETRY" => row
                    .try_get_unchecked::<Vec<u8>, _>(i)
                    .map_or(Value::Null, |b| match String::from_utf8(b) {
                        Ok(s) => Value::String(s),
                        Err(e) => Value::String(format!("<{} bytes>", e.as_bytes().len())),
                    }),
                // DECIMAL stays a string: JSON numbers would lose precision.
                _ => text().map_or(Value::Null, Value::String),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_modes_that_change_tokenizing_are_dropped() {
        assert_eq!(
            safe_sql_mode(
                "ANSI_QUOTES,STRICT_TRANS_TABLES,NO_BACKSLASH_ESCAPES,ANSI,ONLY_FULL_GROUP_BY"
            ),
            "STRICT_TRANS_TABLES,ONLY_FULL_GROUP_BY"
        );
        assert_eq!(safe_sql_mode(""), "");
        assert_eq!(safe_sql_mode("oracle,x'y"), "");
    }

    #[test]
    fn ssl_modes_take_both_vocabularies() {
        assert!(matches!(
            ssl_mode("verify-full"),
            Some(MySqlSslMode::VerifyIdentity)
        ));
        assert!(matches!(
            ssl_mode("VERIFY_CA"),
            Some(MySqlSslMode::VerifyCa)
        ));
        assert!(matches!(ssl_mode("disable"), Some(MySqlSslMode::Disabled)));
        assert!(ssl_mode("sometimes").is_none());
    }
}
