//! Postgres, and what speaks its protocol (Neon: a `[neon]` block adds
//! branches, [`crate::neon`]).
//!
//! - **Read-only:** the session starts with
//!   `default_transaction_read_only=on` and the script runs inside `BEGIN
//!   READ ONLY`.
//! - **Row limit, on the server:** reads run each statement through a
//!   cursor inside the read-only transaction (`DECLARE ... NO SCROLL CURSOR
//!   FOR <statement>`, then `FETCH FORWARD <rows left + 1>`), so the server
//!   produces at most one row past the limit. Writes (`INSERT ...
//!   RETURNING`) and the rare read script the splitter can't cut fall back
//!   to reading the stream and closing the connection at the limit.
//! - **Timeout:** `statement_timeout` on the session, plus the client-side
//!   deadline.
//! - **Cost:** `query.explain`'s plan carries the planner's cost estimates.

use std::str::FromStr;

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::Value;
use sqlparser::dialect::{Dialect, PostgreSqlDialect};
use sqlx::postgres::{PgConnectOptions, PgConnection, PgRow, PgSslMode, PgValueFormat};
use sqlx::{
    AssertSqlSafe, Column, ConnectOptions, Connection as _, Executor, Row, TypeInfo, ValueRef,
};

use super::{
    Capabilities, ConnectArgs, Driver, EngineError, Piece, Plan, RunOutput, Session, Support,
    check_server, collect, db_error, empty_result, float, millis, read_pieces, sql_str,
};
use crate::classify::DANGEROUS_FUNCTIONS;
use crate::schema::{self, TableInfo};
use crate::workspace::{ConnectionFile, Engine};

/// The Postgres [`Driver`].
#[derive(Debug, Clone, Copy, Default)]
pub struct Postgres;

impl Driver for Postgres {
    fn engine(&self) -> Engine {
        Engine::Postgres
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            read_only_session: Support::Yes,
            statement_timeout: Support::Yes,
            server_row_limit: Support::Yes,
            cost_estimate: Support::Partial,
            branches: Support::No,
        }
    }

    fn dialect(&self) -> Box<dyn Dialect> {
        Box::new(PostgreSqlDialect {})
    }

    fn dangerous_functions(&self) -> &'static [&'static str] {
        DANGEROUS_FUNCTIONS
    }

    fn needs_password(&self) -> bool {
        true
    }

    fn check(&self, file: &ConnectionFile) -> Result<(), String> {
        check_server(file, "Postgres", &[])?;
        if let Some(neon) = &file.neon {
            if neon.project_id.trim().is_empty() {
                return Err("`[neon]` needs `project_id`".to_owned());
            }
            if neon.branch.as_deref().is_some_and(|b| b.trim().is_empty()) {
                return Err("`[neon] branch` can't be empty".to_owned());
            }
        }
        Ok(())
    }

    fn connect<'a>(
        &'a self,
        args: ConnectArgs<'a>,
    ) -> BoxFuture<'a, Result<Box<dyn Session>, EngineError>> {
        async move {
            let file = &args.connection.file;
            let mut options = PgConnectOptions::new_without_pgpass()
                .application_name("quarry")
                .options([("statement_timeout", millis(args.limits.timeout).to_string())]);
            if args.read_only {
                options = options.options([("default_transaction_read_only", "on")]);
            }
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
                let mode = PgSslMode::from_str(mode)
                    .map_err(|_| args.config(format!("unknown sslmode {mode:?}")))?;
                options = options.ssl_mode(mode);
            }
            let conn = options.connect().await.map_err(|e| args.fail(e))?;
            Ok(Box::new(PgSession { conn }) as Box<dyn Session>)
        }
        .boxed()
    }
}

struct PgSession {
    conn: PgConnection,
}

impl Session for PgSession {
    fn server_version(&mut self) -> BoxFuture<'_, Result<String, EngineError>> {
        async move {
            sqlx::query_scalar::<_, String>("SELECT version()")
                .fetch_one(&mut self.conn)
                .await
                .map_err(db_error)
        }
        .boxed()
    }

    /// With `read_only`, runs `sql` inside `BEGIN READ ONLY` ...
    /// `ROLLBACK`, each query through a cursor that fetches no more than
    /// the row limit (plus one, to report `truncated`).
    fn run<'a>(
        &'a mut self,
        sql: &'a str,
        read_only: bool,
        row_limit: u32,
    ) -> BoxFuture<'a, Result<RunOutput, EngineError>> {
        async move {
            let conn = &mut self.conn;
            if read_only && let Some(pieces) = read_pieces(Engine::Postgres, sql) {
                return pg_read(conn, &pieces, row_limit).await;
            }
            if read_only {
                conn.execute("BEGIN READ ONLY").await.map_err(db_error)?;
            }
            let mut out = {
                let mut stream =
                    sqlx::raw_sql(AssertSqlSafe(sql.to_owned())).fetch_many(&mut *conn);
                collect(
                    &mut stream,
                    row_limit,
                    pg_row,
                    |r| r.rows_affected(),
                    db_error,
                )
                .await?
            };
            if out.truncated {
                // The stream was dropped mid-result: the connection is
                // unusable, and closing it rolls back.
                return Ok(out);
            }
            if read_only {
                conn.execute("ROLLBACK").await.map_err(db_error)?;
                if out.result_sets.is_empty() {
                    out.result_sets = empty_result(conn.prepare(sql_str(sql)).await.ok());
                }
            }
            Ok(out)
        }
        .boxed()
    }

    fn describe<'a>(
        &'a mut self,
        filter: &'a schema::Filter,
    ) -> BoxFuture<'a, Result<Vec<TableInfo>, EngineError>> {
        schema::postgres(&mut self.conn, filter).boxed()
    }

    fn explain<'a>(&'a mut self, statement: &'a str) -> BoxFuture<'a, Result<Plan, EngineError>> {
        async move {
            let conn = &mut self.conn;
            conn.execute("BEGIN READ ONLY").await.map_err(db_error)?;
            let json: Value = sqlx::query_scalar::<_, sqlx::types::Json<Value>>(sql_str(&format!(
                "EXPLAIN (FORMAT JSON) {statement}"
            )))
            .fetch_one(&mut *conn)
            .await
            .map_err(db_error)?
            .0;
            let lines: Vec<String> = sqlx::query_scalar(sql_str(&format!("EXPLAIN {statement}")))
                .fetch_all(&mut *conn)
                .await
                .map_err(db_error)?;
            conn.execute("ROLLBACK").await.map_err(db_error)?;
            Ok(Plan {
                plan: json,
                text: lines.join("\n"),
            })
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

/// Runs a read script statement by statement in a read-only transaction,
/// queries through cursors, so the server stops at the row limit.
async fn pg_read(
    conn: &mut PgConnection,
    pieces: &[Piece<'_>],
    row_limit: u32,
) -> Result<RunOutput, EngineError> {
    conn.execute("BEGIN READ ONLY").await.map_err(db_error)?;
    let mut out = RunOutput::empty();
    for (i, piece) in pieces.iter().enumerate() {
        let left =
            u32::try_from(u64::from(row_limit).saturating_sub(out.row_count)).unwrap_or(u32::MAX);
        let part = if piece.query {
            let name = format!("quarry_cursor_{i}");
            conn.execute(sql_str(&format!(
                "DECLARE {name} NO SCROLL CURSOR FOR {}",
                piece.text
            )))
            .await
            .map_err(db_error)?;
            // One row past the limit tells `collect` to report truncation.
            let fetch = format!("FETCH FORWARD {} FROM {name}", u64::from(left) + 1);
            let part = {
                let mut stream = sqlx::raw_sql(AssertSqlSafe(fetch)).fetch_many(&mut *conn);
                collect(&mut stream, left, pg_row, |_| 0, db_error).await?
            };
            if !part.truncated {
                conn.execute(sql_str(&format!("CLOSE {name}")))
                    .await
                    .map_err(db_error)?;
            }
            part
        } else {
            // `SHOW`, `EXPLAIN`: small results, read from the stream.
            let mut stream =
                sqlx::raw_sql(AssertSqlSafe(piece.text.to_owned())).fetch_many(&mut *conn);
            collect(&mut stream, left, pg_row, |_| 0, db_error).await?
        };
        out.row_count += part.row_count;
        out.result_sets.extend(part.result_sets);
        if part.truncated {
            // The rest of the script doesn't run; closing the connection
            // rolls the transaction back.
            out.truncated = true;
            return Ok(out);
        }
    }
    conn.execute("ROLLBACK").await.map_err(db_error)?;
    if out.result_sets.is_empty()
        && let [piece] = pieces
    {
        out.result_sets = empty_result(conn.prepare(sql_str(piece.text)).await.ok());
    }
    Ok(out)
}

fn pg_row(row: &PgRow) -> Vec<Value> {
    (0..row.len())
        .map(|i| {
            let Ok(raw) = row.try_get_raw(i) else {
                return Value::Null;
            };
            if raw.is_null() {
                return Value::Null;
            }
            if raw.format() != PgValueFormat::Text {
                return Value::String("<binary>".to_owned());
            }
            let Ok(text) = raw.as_str() else {
                return Value::Null;
            };
            let ty = row.columns()[i].type_info().name().to_owned();
            match ty.as_str() {
                "BOOL" => Value::Bool(text == "t"),
                "INT2" | "INT4" | "INT8" | "OID" => text
                    .parse::<i64>()
                    .map_or_else(|_| Value::String(text.to_owned()), Value::from),
                "FLOAT4" | "FLOAT8" => text
                    .parse::<f64>()
                    .map_or_else(|_| Value::String(text.to_owned()), float),
                "JSON" | "JSONB" => {
                    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
                }
                // NUMERIC stays a string: JSON numbers would lose precision.
                _ => Value::String(text.to_owned()),
            }
        })
        .collect()
}
