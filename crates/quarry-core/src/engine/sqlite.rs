//! SQLite, a file (or `:memory:`) opened in-process.
//!
//! - **Read-only:** the file is opened read-only and `PRAGMA query_only =
//!   ON`.
//! - **Row limit:** statements step on a worker thread that hands rows over
//!   a small bounded channel and stops when the stream is dropped; the
//!   progress handler interrupts it too.
//! - **Timeout:** there is no server to time out, so a progress handler
//!   interrupts the statement at the deadline, for `run`, `explain` and
//!   `describe` alike.

use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::Value;
use sqlparser::dialect::{Dialect, SQLiteDialect};
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection, SqliteRow};
use sqlx::{AssertSqlSafe, ConnectOptions, Connection as _, Executor, Row, TypeInfo, ValueRef};

use super::{
    Capabilities, ConnectArgs, Driver, EngineError, Interrupt, Plan, RunOutput, Session, Support,
    collect, db_error, empty_result, float, sql_str,
};
use crate::classify::DANGEROUS_FUNCTIONS;
use crate::schema::{self, TableInfo};
use crate::workspace::{ConnectionFile, Engine};

/// The SQLite [`Driver`].
#[derive(Debug, Clone, Copy, Default)]
pub struct Sqlite;

impl Driver for Sqlite {
    fn engine(&self) -> Engine {
        Engine::Sqlite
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
        Box::new(SQLiteDialect {})
    }

    fn dangerous_functions(&self) -> &'static [&'static str] {
        DANGEROUS_FUNCTIONS
    }

    fn needs_password(&self) -> bool {
        false
    }

    fn check(&self, file: &ConnectionFile) -> Result<(), String> {
        if file.path.as_deref().is_none_or(str::is_empty) {
            return Err("a SQLite connection needs `path`".to_owned());
        }
        if file.host.is_some()
            || file.port.is_some()
            || file.database.is_some()
            || file.user.is_some()
            || file.sslmode.is_some()
            || file.neon.is_some()
        {
            return Err("a SQLite connection takes only `path` and `tags`".to_owned());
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
                .sqlite_path(args.connection)
                .ok_or_else(|| args.config("a SQLite connection needs `path`"))?;
            let read_only = args.read_only;
            let options = if path.as_os_str() == ":memory:" {
                SqliteConnectOptions::from_str("sqlite::memory:").map_err(|e| args.fail(e))?
            } else {
                SqliteConnectOptions::new()
                    .filename(&path)
                    .read_only(read_only)
                    .create_if_missing(!read_only)
            };
            let options = options.pragma("query_only", if read_only { "ON" } else { "OFF" });
            let conn = options.connect().await.map_err(|e| args.fail(e))?;
            Ok(Box::new(SqliteSession { conn }) as Box<dyn Session>)
        }
        .boxed()
    }
}

struct SqliteSession {
    conn: SqliteConnection,
}

impl Session for SqliteSession {
    fn server_version(&mut self) -> BoxFuture<'_, Result<String, EngineError>> {
        async move {
            sqlx::query_scalar::<_, String>("SELECT sqlite_version()")
                .fetch_one(&mut self.conn)
                .await
                .map_err(db_error)
        }
        .boxed()
    }

    fn run<'a>(
        &'a mut self,
        sql: &'a str,
        read_only: bool,
        row_limit: u32,
    ) -> BoxFuture<'a, Result<RunOutput, EngineError>> {
        async move {
            let conn = &mut self.conn;
            let mut out = {
                let mut stream =
                    sqlx::raw_sql(AssertSqlSafe(sql.to_owned())).fetch_many(&mut *conn);
                collect(
                    &mut stream,
                    row_limit,
                    sqlite_row,
                    |r| r.rows_affected(),
                    db_error,
                )
                .await?
            };
            if read_only && out.result_sets.is_empty() {
                out.result_sets = empty_result(conn.prepare(sql_str(sql)).await.ok());
            }
            Ok(out)
        }
        .boxed()
    }

    fn describe<'a>(
        &'a mut self,
        filter: &'a schema::Filter,
    ) -> BoxFuture<'a, Result<Vec<TableInfo>, EngineError>> {
        schema::sqlite(&mut self.conn, filter).boxed()
    }

    fn explain<'a>(&'a mut self, statement: &'a str) -> BoxFuture<'a, Result<Plan, EngineError>> {
        async move {
            let rows = sqlite_plan_rows(&mut self.conn, statement).await?;
            Ok(sqlite_plan(&rows))
        }
        .boxed()
    }

    /// Installs the progress handler: it stops the statement at the
    /// deadline or once the returned guard is dropped.
    fn arm_interrupt(
        &mut self,
        timeout: Duration,
    ) -> BoxFuture<'_, Result<Option<Interrupt>, EngineError>> {
        async move {
            let stop = Arc::new(AtomicBool::new(false));
            let deadline = Instant::now() + timeout;
            let flag = Arc::clone(&stop);
            self.conn
                .lock_handle()
                .await
                .map_err(db_error)?
                .set_progress_handler(1_000, move || {
                    !flag.load(Ordering::Relaxed) && Instant::now() < deadline
                });
            Ok(Some(Interrupt(stop)))
        }
        .boxed()
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, ()> {
        async move {
            let _ = self.conn.close().await;
        }
        .boxed()
    }
}

async fn sqlite_plan_rows(
    conn: &mut SqliteConnection,
    statement: &str,
) -> Result<Vec<(i64, i64, String)>, EngineError> {
    let rows = sqlx::raw_sql(AssertSqlSafe(format!("EXPLAIN QUERY PLAN {statement}")))
        .fetch_all(&mut *conn)
        .await
        .map_err(db_error)?;
    rows.iter()
        .map(|row| {
            Ok((
                row.try_get::<i64, _>(0).map_err(db_error)?,
                row.try_get::<i64, _>(1).map_err(db_error)?,
                row.try_get::<String, _>(3).map_err(db_error)?,
            ))
        })
        .collect()
}

fn sqlite_plan(rows: &[(i64, i64, String)]) -> Plan {
    let plan = rows
        .iter()
        .map(|(id, parent, detail)| serde_json::json!({ "id": id, "parent": parent, "detail": detail }))
        .collect();
    // Indent each row under its parent.
    let mut depth: std::collections::HashMap<i64, usize> = std::collections::HashMap::new();
    let mut text = String::from("QUERY PLAN");
    for (id, parent, detail) in rows {
        let d = depth.get(parent).map_or(0, |d| d + 1);
        depth.insert(*id, d);
        text.push('\n');
        text.push_str(&"   ".repeat(d));
        text.push_str("`--");
        text.push_str(detail);
    }
    Plan {
        plan: Value::Array(plan),
        text,
    }
}

fn sqlite_row(row: &SqliteRow) -> Vec<Value> {
    (0..row.len())
        .map(|i| {
            let Ok(raw) = row.try_get_raw(i) else {
                return Value::Null;
            };
            if raw.is_null() {
                return Value::Null;
            }
            let storage = raw.type_info().name().to_owned();
            match storage.as_str() {
                "INTEGER" | "BOOLEAN" => row
                    .try_get_unchecked::<i64, _>(i)
                    .map_or(Value::Null, Value::from),
                "REAL" => row
                    .try_get_unchecked::<f64, _>(i)
                    .map_or(Value::Null, float),
                "BLOB" => row
                    .try_get_unchecked::<Vec<u8>, _>(i)
                    .map_or(Value::Null, |b| {
                        Value::String(format!("<{} bytes>", b.len()))
                    }),
                _ => row
                    .try_get_unchecked::<String, _>(i)
                    .map_or(Value::Null, Value::String),
            }
        })
        .collect()
}
