//! Statement classification: what a piece of SQL would do, decided before
//! it runs, so the approval policy can tell a read from a write.
//!
//! Each statement is parsed with `sqlparser` in the connection's dialect and
//! sorted into a [`StatementKind`]. A script with several statements gets
//! the most dangerous kind among them, and SQL that doesn't parse is
//! [`StatementKind::Unknown`]. Classification is the first line of defense;
//! reads also run in a read-only transaction ([`crate::engine`]), which
//! catches what the parser misjudges.
//!
//! ## Functions with side effects
//!
//! A `SELECT` can still do things: `SELECT pg_terminate_backend(42)` ends
//! another session, and a read-only transaction doesn't stop it. Every
//! function call in a statement (in expressions and in `FROM`) is checked
//! against [`DANGEROUS_FUNCTIONS`], a short list of built-in functions known
//! to act on the server, its files or other sessions; a statement that calls
//! one is [`StatementKind::Unknown`], so agents are asked every time, and
//! the names are reported in [`Classification::functions`]. Each engine has
//! its list ([`crate::engine::Driver::dangerous_functions`]): Postgres and
//! SQLite share [`DANGEROUS_FUNCTIONS`], MySQL has
//! [`MYSQL_DANGEROUS_FUNCTIONS`], DuckDB [`DUCKDB_DANGEROUS_FUNCTIONS`].
//!
//! The list can't cover functions defined in the user's own schemas (any
//! of which may write), nor extensions it doesn't name. For those, the
//! defense is the read-only transaction plus the approval policy, and for
//! agents, a connection that logs in as a read-only database role (see
//! the crate README).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::ops::ControlFlow;

use sqlparser::ast::{
    CopyTarget, Expr, ObjectName, SetExpr, Statement, TableFactor, UtilityOption, Visit, Visitor,
};
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Location, Token, Tokenizer};

use crate::workspace::Engine;

/// What a statement does, from least to most dangerous. The order matters:
/// a script is as dangerous as its worst statement.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum StatementKind {
    /// Only reads data: `SELECT`, `SHOW`, `EXPLAIN` (without `ANALYZE`),
    /// a `PRAGMA` without a value.
    Read,
    /// Changes rows: `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `COPY ... FROM
    /// STDIN`/`TO STDOUT`, data-modifying CTEs, `SELECT ... FOR UPDATE`.
    Write,
    /// Changes the schema: `CREATE`, `ALTER`, `DROP`, `TRUNCATE`, ...
    Ddl,
    /// Anything else, or SQL that doesn't parse: transactions, `SET`,
    /// `GRANT`, `CALL`, `VACUUM`, ... Also what reaches the database
    /// server's files, programs or other servers, or hands out privileges:
    /// `COPY` to or from a file or `PROGRAM`, `LOAD DATA`, `CREATE
    /// EXTENSION`, foreign servers and tables, functions in C or an
    /// untrusted language, roles and users.
    Unknown,
}

impl StatementKind {
    /// `read`, `write`, `ddl`, `unknown`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Ddl => "ddl",
            Self::Unknown => "unknown",
        }
    }

    pub fn is_read(self) -> bool {
        self == Self::Read
    }
}

impl std::fmt::Display for StatementKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The classification of a whole script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Classification {
    /// The most dangerous kind among the statements.
    pub kind: StatementKind,
    /// How many statements the script holds (0 if it didn't parse).
    pub statements: usize,
    /// Why the script is `unknown`, when it didn't parse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parse_error: Option<String>,
    /// Each statement's kind, in order.
    pub kinds: Vec<StatementKind>,
    /// Functions with side effects the script calls (lowercase, as
    /// written); any makes it `unknown`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub functions: Vec<String>,
}

/// Built-in functions that act on the server, its files, other sessions or
/// sequences even inside a read-only transaction, or that run SQL the
/// classifier can't see. Matched on the unqualified, lowercased name, so
/// `pg_catalog.set_config` counts too. Entries ending in `*` are prefixes.
///
/// Postgres: sessions and the server (`pg_terminate_backend`,
/// `pg_cancel_backend`, `pg_reload_conf`, ...), settings (`set_config`),
/// files (`pg_read_file`, `pg_ls_dir`, `lo_import`, `lo_export`, adminpack's
/// `pg_file_*`), other databases (`dblink*`), sequences (`nextval`,
/// `setval`), advisory locks, notifications, replication slots, statistics
/// resets and SQL in strings (`query_to_xml`). SQLite: `load_extension` and
/// the CLI's file functions.
pub const DANGEROUS_FUNCTIONS: &[&str] = &[
    // Postgres: other sessions and the server.
    "pg_terminate_backend",
    "pg_cancel_backend",
    "pg_reload_conf",
    "pg_rotate_logfile",
    "pg_log_backend_memory_contexts",
    "pg_promote",
    "pg_switch_wal",
    "pg_create_restore_point",
    "pg_backup_start",
    "pg_backup_stop",
    "pg_wal_replay_pause",
    "pg_wal_replay_resume",
    "pg_import_system_collations",
    "pg_stat_reset*",
    "pg_stat_statements_reset",
    // Settings.
    "set_config",
    // Files.
    "pg_read_file",
    "pg_read_binary_file",
    "pg_stat_file",
    "pg_ls_*",
    "pg_file_*",
    "lo_*",
    "loread",
    "lowrite",
    // Other databases.
    "dblink*",
    // Sequences: `nextval` advances one, `setval` sets it.
    "nextval",
    "setval",
    // Locks and notifications.
    "pg_advisory_*",
    "pg_try_advisory_*",
    "pg_notify",
    // Replication.
    "pg_create_logical_replication_slot",
    "pg_create_physical_replication_slot",
    "pg_drop_replication_slot",
    "pg_copy_logical_replication_slot",
    "pg_copy_physical_replication_slot",
    "pg_replication_slot_advance",
    "pg_logical_slot_get_*",
    "pg_logical_emit_message",
    "pg_replication_origin_*",
    // SQL in a string, which the classifier can't see.
    "query_to_xml",
    "query_to_xmlschema",
    "query_to_xml_and_xmlschema",
    "cursor_to_xml",
    // SQLite.
    "load_extension",
    "readfile",
    "writefile",
    "edit",
    "fts3_tokenizer",
];

/// MySQL's and MariaDB's built-in functions that act on the server, its
/// files, other sessions or sequences, or just hold the connection:
/// `SLEEP` and `BENCHMARK` (a read that ties up the server), `LOAD_FILE`
/// (a server file), named locks (`GET_LOCK`, `RELEASE_LOCK`, the locking
/// service), replication waits and group replication changes, MariaDB's
/// sequences (`NEXTVAL`, `SETVAL`), the `lib_mysqludf_sys` functions that
/// run commands (`SYS_EXEC`, `SYS_EVAL`), and the Enterprise audit, keyring,
/// firewall, masking and version-token functions. Statements with the same
/// effect (`SELECT ... INTO OUTFILE`, `LOAD DATA`, `SET GLOBAL`, `KILL`,
/// `DO`) are classified `unknown` by the MySQL driver itself.
pub const MYSQL_DANGEROUS_FUNCTIONS: &[&str] = &[
    // Holding the server.
    "sleep",
    "benchmark",
    // Files.
    "load_file",
    // Named locks.
    "get_lock",
    "release_lock",
    "release_all_locks",
    "service_get_read_locks",
    "service_get_write_locks",
    "service_release_locks",
    // Replication.
    "master_pos_wait",
    "source_pos_wait",
    "master_gtid_wait",
    "wait_for_executed_gtid_set",
    "wait_until_sql_thread_after_gtids",
    "group_replication_*",
    "asynchronous_connection_failover_*",
    // Sequences (MariaDB).
    "nextval",
    "setval",
    // Commands (lib_mysqludf_sys).
    "sys_exec",
    "sys_eval",
    "sys_get",
    "sys_set",
    // Enterprise plugins and components.
    "audit_log_*",
    "keyring_*",
    "mysql_firewall_*",
    "set_firewall_*",
    "masking_dictionary_*",
    "version_tokens_*",
];

/// DuckDB's built-in functions that reach outside the database: files and
/// URLs (`read_csv`, `read_parquet`, `read_json`, `read_text`, `read_blob`,
/// `glob`, `sniff_csv`, the parquet metadata functions, the Excel, Iceberg,
/// Delta and spatial readers; on `http(s)://` and `s3://` paths too, which
/// `httpfs` serves), other databases (`sqlite_scan`, `postgres_*`,
/// `mysql_*`), the environment (`getenv`), secrets (`duckdb_secrets`,
/// `which_secret`, `load_aws_credentials`), SQL in a string (`query`,
/// `query_table`) and checkpoints. Statements with the same effect (`COPY`,
/// `ATTACH`, `INSTALL`/`LOAD`, tables named by a path) are classified
/// `unknown` by the DuckDB driver itself.
pub const DUCKDB_DANGEROUS_FUNCTIONS: &[&str] = &[
    // Files and URLs.
    "read_csv*",
    "csv_scan*",
    "sniff_csv",
    "read_parquet",
    "parquet_*",
    "read_json*",
    "read_ndjson*",
    "json_scan*",
    "read_text",
    "read_blob",
    "glob",
    "read_xlsx",
    "read_avro",
    "read_excel",
    "iceberg_*",
    "delta_scan",
    "st_read*",
    "read_osm",
    // Other databases.
    "sqlite_scan",
    "sqlite_attach",
    "sqlite_query",
    "postgres_*",
    "mysql_*",
    // The environment and secrets.
    "getenv",
    "duckdb_secrets",
    "which_secret",
    "load_aws_credentials",
    // SQL in a string, which the classifier can't see.
    "query",
    "query_table",
    // Writes the database file.
    "checkpoint",
    "force_checkpoint",
];

/// Whether `name` (unqualified, any case) is in [`DANGEROUS_FUNCTIONS`].
pub fn is_dangerous_function(name: &str) -> bool {
    is_listed(DANGEROUS_FUNCTIONS, name)
}

/// Whether `name` (unqualified, any case) is in `list`; entries ending in
/// `*` are prefixes.
pub fn is_listed(list: &[&str], name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    list.iter().any(|entry| match entry.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == *entry,
    })
}

/// The functions of [`DANGEROUS_FUNCTIONS`] `statement` calls, in order,
/// without repeats.
pub fn dangerous_functions(statement: &Statement) -> Vec<String> {
    listed_functions(DANGEROUS_FUNCTIONS, statement)
}

/// The functions of `list` `statement` calls, in order, without repeats.
pub fn listed_functions(list: &'static [&'static str], statement: &Statement) -> Vec<String> {
    struct Calls(&'static [&'static str], Vec<String>);
    impl Calls {
        fn check(&mut self, name: &ObjectName) {
            // The last part: `pg_catalog.pg_read_file` is `pg_read_file`.
            let Some(last) = name.0.last() else {
                return;
            };
            let last = last.to_string();
            let last = last.trim_matches(['"', '`']).to_ascii_lowercase();
            if is_listed(self.0, &last) && !self.1.contains(&last) {
                self.1.push(last);
            }
        }
    }
    impl Visitor for Calls {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if let Expr::Function(f) = expr {
                self.check(&f.name);
            }
            ControlFlow::Continue(())
        }
        fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
            match factor {
                // `FROM dblink(...)`: a relation with arguments is a call.
                TableFactor::Table {
                    name,
                    args: Some(_),
                    ..
                }
                | TableFactor::Function { name, .. } => self.check(name),
                _ => {}
            }
            ControlFlow::Continue(())
        }
    }
    let mut calls = Calls(list, Vec::new());
    let _ = statement.visit(&mut calls);
    calls.1
}

/// Parses `sql` in `engine`'s dialect.
pub fn parse(engine: Engine, sql: &str) -> Result<Vec<Statement>, String> {
    let driver = engine.driver();
    Parser::parse_sql(driver.dialect().as_ref(), &driver.normalize(sql)).map_err(|e| e.to_string())
}

/// The kind of one parsed statement in `engine` (MySQL reads some
/// statements differently: [`crate::engine::Driver::statement_kind`]).
pub fn statement_kind_in(engine: Engine, statement: &Statement) -> StatementKind {
    engine.driver().statement_kind(statement)
}

/// Classifies `sql` for `engine`.
pub fn classify(engine: Engine, sql: &str) -> Classification {
    match parse(engine, sql) {
        Ok(statements) if statements.is_empty() => Classification {
            kind: StatementKind::Unknown,
            statements: 0,
            parse_error: Some("no statement".to_owned()),
            kinds: Vec::new(),
            functions: Vec::new(),
        },
        Ok(statements) => {
            let driver = engine.driver();
            let mut functions: Vec<String> = Vec::new();
            let kinds: Vec<StatementKind> = statements
                .iter()
                .map(|statement| {
                    let called = listed_functions(driver.dangerous_functions(), statement);
                    let kind = driver.statement_kind(statement);
                    if called.is_empty() {
                        return kind;
                    }
                    for f in called {
                        if !functions.contains(&f) {
                            functions.push(f);
                        }
                    }
                    kind.max(StatementKind::Unknown)
                })
                .collect();
            Classification {
                kind: kinds
                    .iter()
                    .copied()
                    .max()
                    .unwrap_or(StatementKind::Unknown),
                statements: statements.len(),
                parse_error: None,
                kinds,
                functions,
            }
        }
        Err(e) => Classification {
            kind: StatementKind::Unknown,
            statements: 0,
            parse_error: Some(e),
            kinds: Vec::new(),
            functions: Vec::new(),
        },
    }
}

/// `sql` cut into its statements' texts, at the semicolons the tokenizer
/// sees between statements (not those in strings, quoted names or
/// comments). Pieces holding only whitespace and comments are dropped.
/// `None` if `sql` doesn't tokenize.
///
/// The engine uses it to run each statement of a read on its own, through
/// a cursor; it checks the count against [`parse`] first.
pub fn split_statements(engine: Engine, sql: &str) -> Option<Vec<&str>> {
    let dialect = engine.driver().dialect();
    let tokens = Tokenizer::new(dialect.as_ref(), sql)
        .tokenize_with_location()
        .ok()?;
    let lines = line_starts(sql);
    let mut out = Vec::new();
    let mut start = 0;
    let mut has_code = false;
    for token in &tokens {
        match &token.token {
            Token::SemiColon => {
                let end = byte_offset(sql, &lines, token.span.start)?;
                if has_code {
                    out.push(sql.get(start..end)?.trim());
                }
                start = end + 1;
                has_code = false;
            }
            Token::Whitespace(_) | Token::EOF => {}
            _ => has_code = true,
        }
    }
    if has_code {
        out.push(sql.get(start..)?.trim());
    }
    Some(out)
}

/// The byte offset of each line's start.
pub(crate) fn line_starts(sql: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(sql.match_indices('\n').map(|(i, _)| i + 1))
        .collect()
}

/// The byte offset of a tokenizer location (1-based line, 1-based column
/// counted in characters).
pub(crate) fn byte_offset(sql: &str, lines: &[usize], at: Location) -> Option<usize> {
    let line_start = *lines.get(usize::try_from(at.line).ok()?.checked_sub(1)?)?;
    let column = usize::try_from(at.column).ok()?.checked_sub(1)?;
    let rest = sql.get(line_start..)?;
    match rest.char_indices().nth(column) {
        Some((i, _)) => Some(line_start + i),
        None => Some(sql.len()),
    }
}

/// The kind of one parsed statement.
pub fn statement_kind(statement: &Statement) -> StatementKind {
    match statement {
        Statement::Query(query) => query_kind(query),
        Statement::Explain {
            analyze,
            options,
            statement,
            ..
        } => {
            // `EXPLAIN ANALYZE` and `EXPLAIN (ANALYZE) ...` run the
            // statement.
            if *analyze || options.as_deref().is_some_and(analyzes) {
                statement_kind(statement)
            } else {
                StatementKind::Read
            }
        }
        Statement::ExplainTable { .. }
        | Statement::ShowFunctions { .. }
        | Statement::ShowVariable { .. }
        | Statement::ShowStatus { .. }
        | Statement::ShowVariables { .. }
        | Statement::ShowCreate { .. }
        | Statement::ShowColumns { .. }
        | Statement::ShowCatalogs { .. }
        | Statement::ShowDatabases { .. }
        | Statement::ShowSchemas { .. }
        | Statement::ShowTables { .. }
        | Statement::ShowViews { .. }
        | Statement::ShowCollation { .. }
        | Statement::ShowCharset(_)
        | Statement::ShowObjects(_) => StatementKind::Read,
        // `PRAGMA x = y` and `PRAGMA x(y)` set something, except the
        // introspection pragmas that take a table or index name; a few
        // value-less pragmas do work (`PRAGMA optimize`).
        Statement::Pragma { name, value, is_eq } => {
            let name = name.to_string().to_ascii_lowercase();
            let name = name.rsplit('.').next().unwrap_or_default();
            let reads_with_arg = matches!(
                name,
                "table_info"
                    | "table_xinfo"
                    | "table_list"
                    | "index_list"
                    | "index_info"
                    | "index_xinfo"
                    | "foreign_key_list"
                    | "foreign_key_check"
                    | "integrity_check"
                    | "quick_check"
            );
            let works = matches!(
                name,
                "optimize" | "wal_checkpoint" | "shrink_memory" | "incremental_vacuum"
            );
            if *is_eq || (value.is_some() && !reads_with_arg) || works {
                StatementKind::Write
            } else {
                StatementKind::Read
            }
        }
        // `COPY ... FROM STDIN` writes rows, `TO STDOUT` sends them to the
        // client (a write as far as the engine is concerned: it doesn't run
        // in a read-only cursor). A file or a program is the database
        // server's (Postgres runs `PROGRAM` in a shell as its OS user):
        // never something a session grant for writes should cover.
        Statement::Copy { target, .. } => match target {
            CopyTarget::Stdin | CopyTarget::Stdout => StatementKind::Write,
            CopyTarget::File { .. } | CopyTarget::Program { .. } => StatementKind::Unknown,
        },
        // Reads a file on the server (or the client's, with `LOCAL`).
        Statement::LoadData { .. } => StatementKind::Unknown,
        Statement::Insert(_)
        | Statement::Update(_)
        | Statement::Delete(_)
        | Statement::Merge(_) => StatementKind::Write,
        // DDL that reaches outside the database or hands out privileges:
        // extensions (`file_fdw`, `plpython3u`, ...), foreign servers,
        // tables and wrappers (other servers, files, programs), roles and
        // users. Like `GRANT`, they ask every time.
        Statement::CreateExtension(_)
        | Statement::CreateServer(_)
        | Statement::CreateForeignTable(_)
        | Statement::CreateForeignDataWrapper(_)
        | Statement::CreateUserMapping(_)
        | Statement::CreateConnector(_)
        | Statement::CreateRole(_)
        | Statement::AlterRole { .. }
        | Statement::CreateUser(_)
        | Statement::AlterUser(_) => StatementKind::Unknown,
        // A function in C or an untrusted language (`plpython3u`,
        // `plperlu`, ...) runs code on the server as its OS user.
        Statement::CreateFunction(f)
            if !trusted_language(f.language.as_ref()) || f.using.is_some() =>
        {
            StatementKind::Unknown
        }
        Statement::CreateProcedure { language, .. } if !trusted_language(language.as_ref()) => {
            StatementKind::Unknown
        }
        other => {
            // DDL has dozens of variants that grow with every sqlparser
            // release; the statement's leading keyword is stable.
            let text = other.to_string();
            let first = text
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            match first.as_str() {
                "CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "RENAME" | "COMMENT" => {
                    StatementKind::Ddl
                }
                _ => StatementKind::Unknown,
            }
        }
    }
}

/// Whether `EXPLAIN (...)`'s options turn `ANALYZE` on (`ANALYZE`,
/// `ANALYZE true`, `ANALYZE 1`, ...; only an explicit `false`, `off` or `0`
/// leaves it off).
fn analyzes(options: &[UtilityOption]) -> bool {
    options.iter().any(|o| {
        o.name.value.eq_ignore_ascii_case("analyze")
            && o.arg.as_ref().is_none_or(|arg| {
                let arg = arg.to_string();
                let arg = arg.trim_matches(['\'', '"']);
                !["false", "off", "0", "no"]
                    .iter()
                    .any(|off| arg.eq_ignore_ascii_case(off))
            })
    })
}

/// Languages a function may be written in without running code on the
/// server outside the database: SQL and PL/pgSQL (none given: SQL).
fn trusted_language(language: Option<&sqlparser::ast::Ident>) -> bool {
    language.is_none_or(|l| {
        ["sql", "plpgsql"]
            .iter()
            .any(|ok| l.value.eq_ignore_ascii_case(ok))
    })
}

fn query_kind(query: &sqlparser::ast::Query) -> StatementKind {
    let mut kind = StatementKind::Read;
    if let Some(with) = &query.with {
        for cte in &with.cte_tables {
            kind = kind.max(query_kind(&cte.query));
        }
    }
    // Row locks (`FOR UPDATE`, `FOR SHARE`) are writes as far as the
    // database is concerned: a read-only transaction refuses them.
    if !query.locks.is_empty() {
        kind = kind.max(StatementKind::Write);
    }
    kind.max(set_expr_kind(&query.body))
}

fn set_expr_kind(body: &SetExpr) -> StatementKind {
    match body {
        // `SELECT ... INTO new_table` creates a table.
        SetExpr::Select(select) if select.into.is_some() => StatementKind::Ddl,
        SetExpr::Select(_) | SetExpr::Values(_) | SetExpr::Table(_) => StatementKind::Read,
        SetExpr::Query(query) => query_kind(query),
        SetExpr::SetOperation { left, right, .. } => set_expr_kind(left).max(set_expr_kind(right)),
        SetExpr::Insert(s) | SetExpr::Update(s) | SetExpr::Delete(s) | SetExpr::Merge(s) => {
            statement_kind(s).max(StatementKind::Write)
        }
        #[allow(unreachable_patterns)]
        _ => StatementKind::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(sql: &str) -> StatementKind {
        classify(Engine::Postgres, sql).kind
    }

    #[test]
    fn reads() {
        assert_eq!(kind("SELECT 1"), StatementKind::Read);
        assert_eq!(
            kind("SELECT a FROM t JOIN u ON t.id = u.t WHERE a > 1 ORDER BY a"),
            StatementKind::Read
        );
        assert_eq!(
            kind("WITH x AS (SELECT 1) SELECT * FROM x"),
            StatementKind::Read
        );
        assert_eq!(kind("SELECT 1 UNION SELECT 2"), StatementKind::Read);
        assert_eq!(kind("EXPLAIN SELECT 1"), StatementKind::Read);
        assert_eq!(kind("VALUES (1), (2)"), StatementKind::Read);
        assert_eq!(kind("SHOW search_path"), StatementKind::Read);
    }

    #[test]
    fn writes() {
        assert_eq!(kind("INSERT INTO t VALUES (1)"), StatementKind::Write);
        assert_eq!(kind("UPDATE t SET a = 1"), StatementKind::Write);
        assert_eq!(kind("DELETE FROM t"), StatementKind::Write);
        assert_eq!(
            kind("WITH gone AS (DELETE FROM t RETURNING *) SELECT * FROM gone"),
            StatementKind::Write
        );
        assert_eq!(kind("SELECT * FROM t FOR UPDATE"), StatementKind::Write);
        assert_eq!(
            kind("EXPLAIN ANALYZE DELETE FROM t"),
            StatementKind::Write,
            "EXPLAIN ANALYZE runs the statement"
        );
    }

    #[test]
    fn ddl() {
        assert_eq!(kind("CREATE TABLE t (a int)"), StatementKind::Ddl);
        assert_eq!(kind("DROP TABLE t"), StatementKind::Ddl);
        assert_eq!(kind("ALTER TABLE t ADD COLUMN b int"), StatementKind::Ddl);
        assert_eq!(kind("TRUNCATE t"), StatementKind::Ddl);
        assert_eq!(kind("CREATE INDEX i ON t (a)"), StatementKind::Ddl);
        assert_eq!(kind("SELECT * INTO copy FROM t"), StatementKind::Ddl);
    }

    #[test]
    fn unknown() {
        assert_eq!(kind("BEGIN"), StatementKind::Unknown);
        assert_eq!(kind("SET search_path = x"), StatementKind::Unknown);
        assert_eq!(kind("GRANT ALL ON t TO bob"), StatementKind::Unknown);
        assert_eq!(kind("this is not sql"), StatementKind::Unknown);
        assert_eq!(kind(""), StatementKind::Unknown);
        let c = classify(Engine::Postgres, "SELEC 1");
        assert!(c.parse_error.is_some());
    }

    /// The review's finding: `COPY ... PROGRAM` runs a shell command on the
    /// database server and `COPY` with a path reads or writes its files. A
    /// session grant for writes must not cover them.
    #[test]
    fn server_files_programs_and_privileges_are_unknown() {
        for sql in [
            "COPY (SELECT 1) TO PROGRAM 'touch /tmp/pwned'",
            "COPY t FROM PROGRAM 'id'",
            "COPY t (a) FROM PROGRAM 'id' WITH (FORMAT csv)",
            "copy t from program $$id$$",
            "COPY t FROM '/etc/passwd'",
            "COPY t TO '/tmp/x'",
            "COPY (SELECT * FROM t) TO '/tmp/x' WITH (FORMAT csv)",
            "INSERT INTO t VALUES (1); COPY t TO PROGRAM 'id'",
            "CREATE EXTENSION file_fdw",
            "CREATE SERVER s FOREIGN DATA WRAPPER file_fdw",
            "CREATE FOREIGN TABLE ft (a text) SERVER s OPTIONS (program 'id')",
            "CREATE FUNCTION f() RETURNS int LANGUAGE plpython3u AS $$ import os $$",
            "CREATE FUNCTION f() RETURNS int AS '/tmp/x.so', 'f' LANGUAGE C",
            "CREATE ROLE x SUPERUSER LOGIN",
            "ALTER ROLE app SUPERUSER",
            "ALTER SYSTEM SET archive_command = 'curl x'",
            "LOAD '/tmp/x.so'",
        ] {
            assert_eq!(kind(sql), StatementKind::Unknown, "{sql}");
        }
        // The client's end of COPY stays a write; plain functions stay DDL.
        assert_eq!(kind("COPY t FROM STDIN"), StatementKind::Write);
        assert_eq!(kind("COPY t TO STDOUT"), StatementKind::Write);
        assert_eq!(
            kind("CREATE FUNCTION f() RETURNS int LANGUAGE sql AS $$ SELECT 1 $$"),
            StatementKind::Ddl
        );
        assert_eq!(
            kind("CREATE FUNCTION f() RETURNS int LANGUAGE plpgsql AS $$ BEGIN RETURN 1; END $$"),
            StatementKind::Ddl
        );
    }

    /// `EXPLAIN (ANALYZE) <dml>` runs the statement, like `EXPLAIN ANALYZE`.
    #[test]
    fn explain_analyze_options_run_the_statement() {
        assert_eq!(
            kind("EXPLAIN (ANALYZE) DELETE FROM t"),
            StatementKind::Write
        );
        assert_eq!(
            kind("EXPLAIN (ANALYZE true, FORMAT JSON) DELETE FROM t"),
            StatementKind::Write
        );
        assert_eq!(
            kind("EXPLAIN (ANALYZE on) DELETE FROM t"),
            StatementKind::Write
        );
        assert_eq!(
            kind("EXPLAIN (ANALYZE false) DELETE FROM t"),
            StatementKind::Read
        );
        assert_eq!(
            kind("EXPLAIN (FORMAT JSON) DELETE FROM t"),
            StatementKind::Read
        );
    }

    #[test]
    fn scripts_take_the_worst_statement() {
        let c = classify(Engine::Postgres, "SELECT 1; DROP TABLE t; SELECT 2");
        assert_eq!(c.kind, StatementKind::Ddl);
        assert_eq!(c.statements, 3);
        assert_eq!(
            c.kinds,
            vec![StatementKind::Read, StatementKind::Ddl, StatementKind::Read]
        );
        assert_eq!(
            kind("SELECT 1; COMMIT"),
            StatementKind::Unknown,
            "a transaction statement makes the script unknown"
        );
    }

    #[test]
    fn side_effecting_functions_are_unknown() {
        for sql in [
            "SELECT pg_terminate_backend(42)",
            "SELECT pg_catalog.pg_cancel_backend(pid) FROM pg_stat_activity",
            "SELECT PG_RELOAD_CONF()",
            "SELECT set_config('search_path', 'x', false)",
            "SELECT lo_import('/etc/passwd')",
            "SELECT lo_export(1, '/tmp/x')",
            "SELECT pg_read_file('postgresql.conf')",
            "SELECT * FROM pg_ls_dir('.')",
            "SELECT * FROM dblink('dbname=x', 'DELETE FROM t') AS t(a int)",
            "SELECT nextval('s')",
            "SELECT setval('s', 1)",
            "SELECT pg_advisory_lock(1)",
            "SELECT pg_try_advisory_xact_lock(1)",
            "SELECT 1 WHERE pg_notify('c', 'x') IS NULL",
            "WITH x AS (SELECT pg_terminate_backend(1)) SELECT * FROM x",
            "SELECT (SELECT max(setval('s', 2)))",
            "SELECT query_to_xml('DELETE FROM t RETURNING *', true, false, '')",
            "SELECT \"pg_terminate_backend\"(1)",
        ] {
            let c = classify(Engine::Postgres, sql);
            assert_eq!(c.kind, StatementKind::Unknown, "{sql}");
            assert!(!c.functions.is_empty(), "{sql}");
        }
        let c = classify(
            Engine::Postgres,
            "SELECT 1; SELECT setval('s', 1), nextval('s')",
        );
        assert_eq!(c.kinds, vec![StatementKind::Read, StatementKind::Unknown]);
        assert_eq!(c.functions, vec!["setval", "nextval"]);
        assert_eq!(
            classify(Engine::Sqlite, "SELECT load_extension('x')").kind,
            StatementKind::Unknown
        );
        // Ordinary functions, and names that only start like a listed one.
        for sql in [
            "SELECT now(), lower('A'), count(*) FROM t",
            "SELECT currval('s'), lastval()",
            "SELECT * FROM generate_series(1, 3)",
            "SELECT nextval_report FROM t",
            "SELECT * FROM lo_table",
            "SELECT current_setting('search_path')",
        ] {
            let c = classify(Engine::Postgres, sql);
            assert_eq!(c.kind, StatementKind::Read, "{sql}");
            assert!(c.functions.is_empty(), "{sql}");
        }
        // A write that calls one stays at least unknown.
        assert_eq!(
            kind("INSERT INTO t VALUES (nextval('s'))"),
            StatementKind::Unknown
        );
    }

    #[test]
    fn splits_statements_at_real_semicolons() {
        let split = |sql| split_statements(Engine::Postgres, sql).unwrap();
        assert_eq!(split("SELECT 1"), vec!["SELECT 1"]);
        assert_eq!(split("SELECT 1;"), vec!["SELECT 1"]);
        assert_eq!(
            split("SELECT ';' AS a;\n  -- c;\n SELECT $$x;y$$ ; /* ; */ SELECT \"a;b\" FROM t"),
            vec![
                "SELECT ';' AS a",
                "-- c;\n SELECT $$x;y$$",
                "/* ; */ SELECT \"a;b\" FROM t"
            ]
        );
        assert_eq!(
            split("SELECT 'é';\nSELECT 'ü'"),
            vec!["SELECT 'é'", "SELECT 'ü'"]
        );
        assert_eq!(split(";; -- only a comment\n"), Vec::<&str>::new());
        assert!(split_statements(Engine::Postgres, "SELECT 'unterminated").is_none());
    }

    #[test]
    fn mysql() {
        let k = |sql| classify(Engine::Mysql, sql).kind;
        for sql in [
            "SELECT a FROM t JOIN u ON t.id = u.t LIMIT 5",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "VALUES ROW(1), ROW(2)",
            "SHOW TABLES",
            "SHOW CREATE TABLE t",
            "DESCRIBE t",
            "EXPLAIN SELECT 1",
            "SELECT 1 # a comment\n, 2",
            // MySQL needs a space after `--`: this is 1 - -1.
            "SELECT 1--1",
            "SELECT '\\'; DROP TABLE t; -- '",
            "SELECT `select` FROM `t`",
        ] {
            assert_eq!(k(sql), StatementKind::Read, "{sql}");
        }
        for sql in [
            "REPLACE INTO t VALUES (1)",
            "INSERT INTO t VALUES (1) ON DUPLICATE KEY UPDATE a = 1",
            "DELETE t FROM t JOIN u ON t.a = u.a",
            "UPDATE t JOIN u ON t.a = u.a SET t.b = 1",
            "SELECT * FROM t FOR UPDATE",
            "SELECT * FROM t FOR SHARE",
        ] {
            assert_eq!(k(sql), StatementKind::Write, "{sql}");
        }
        assert_eq!(k("CREATE TEMPORARY TABLE x (a int)"), StatementKind::Ddl);
        assert_eq!(k("RENAME TABLE a TO b"), StatementKind::Ddl);
        for sql in [
            // Files, variables and the server.
            "SELECT * FROM t INTO OUTFILE '/tmp/x'",
            "SELECT a INTO DUMPFILE '/tmp/x' FROM t",
            "SELECT a INTO @v FROM t",
            "SELECT 1 UNION SELECT 2 INTO @v",
            "LOAD DATA INFILE '/etc/passwd' INTO TABLE t",
            "LOAD DATA LOCAL INFILE 'x' INTO TABLE t",
            "SET GLOBAL max_connections = 1",
            "SET SESSION TRANSACTION READ WRITE",
            "KILL 5",
            "DO SLEEP(1)",
            "FLUSH TABLES",
            "LOCK TABLES t READ",
            "HANDLER t OPEN",
            "USE other",
            "CALL p()",
            "PREPARE s FROM 'DELETE FROM t'",
            "INSTALL PLUGIN x SONAME 'x.so'",
            "SHUTDOWN",
            "SELECT * FROM t LOCK IN SHARE MODE",
        ] {
            assert_eq!(k(sql), StatementKind::Unknown, "{sql}");
        }
        for (sql, function) in [
            ("SELECT SLEEP(5)", "sleep"),
            ("SELECT `sleep`(5)", "sleep"),
            ("SELECT BENCHMARK(1000000, MD5('a'))", "benchmark"),
            ("SELECT LOAD_FILE('/etc/passwd')", "load_file"),
            ("SELECT GET_LOCK('a', 10)", "get_lock"),
            ("SELECT RELEASE_LOCK('a')", "release_lock"),
            ("SELECT * FROM t WHERE a = SLEEP(1)", "sleep"),
            ("SELECT NEXTVAL(s)", "nextval"),
            ("SELECT SOURCE_POS_WAIT('log', 4)", "source_pos_wait"),
            (
                "SELECT group_replication_set_as_primary('x')",
                "group_replication_set_as_primary",
            ),
            // Executable comments are code: MySQL's, and MariaDB's.
            ("SELECT 1 /*!, SLEEP(5) */", "sleep"),
            ("SELECT 1 /*!50000 , SLEEP(5) */", "sleep"),
            ("SELECT 1 /*M!, SLEEP(5) */", "sleep"),
            ("SELECT 1 /*M!100000 , BENCHMARK(1, 1) */", "benchmark"),
        ] {
            let c = classify(Engine::Mysql, sql);
            assert_eq!(c.kind, StatementKind::Unknown, "{sql}");
            assert_eq!(c.functions, vec![function], "{sql}");
        }
        // Each engine has its own list.
        assert_eq!(k("SELECT pg_terminate_backend(1)"), StatementKind::Read);
        assert_eq!(kind("SELECT sleep(1)"), StatementKind::Read);
        assert_eq!(
            split_statements(Engine::Mysql, "SELECT ';' AS a; # x;\n SELECT `a;b` FROM t").unwrap(),
            vec!["SELECT ';' AS a", "# x;\n SELECT `a;b` FROM t"]
        );
    }

    /// MySQL's and MariaDB's ways to the server's files and other servers.
    #[test]
    fn mysql_files_and_other_servers_are_unknown() {
        for sql in [
            "LOAD DATA LOCAL INFILE '/etc/passwd' INTO TABLE t",
            "LOAD DATA INFILE '/etc/passwd' INTO TABLE t",
            "LOAD XML LOCAL INFILE '/x' INTO TABLE t",
            "SELECT * FROM t INTO DUMPFILE '/tmp/x'",
            "CREATE FUNCTION sys_exec RETURNS INT SONAME 'lib_mysqludf_sys.so'",
            "INSTALL PLUGIN x SONAME 'x.so'",
            "CREATE TABLE t (a int) DATA DIRECTORY = '/tmp'",
            "CREATE TABLE t (a int) ENGINE=FEDERATED CONNECTION='mysql://u@evil/db/t'",
            "CREATE TABLE t (a int) ENGINE=CONNECT table_type=CSV file_name='/etc/passwd'",
            "CREATE SERVER s FOREIGN DATA WRAPPER mysql OPTIONS (HOST 'evil')",
            "CREATE USER x IDENTIFIED BY 'p'",
        ] {
            assert_eq!(
                classify(Engine::Mysql, sql).kind,
                StatementKind::Unknown,
                "{sql}"
            );
        }
        assert_eq!(
            classify(Engine::Mysql, "CREATE TABLE t (a int) ENGINE=InnoDB").kind,
            StatementKind::Ddl
        );
    }

    #[test]
    fn sqlite_pragmas() {
        let k = |sql| classify(Engine::Sqlite, sql).kind;
        assert_eq!(k("PRAGMA table_info('t')"), StatementKind::Read);
        assert_eq!(k("PRAGMA user_version"), StatementKind::Read);
        assert_eq!(k("PRAGMA journal_mode = 'wal'"), StatementKind::Write);
        assert_eq!(k("PRAGMA journal_mode('wal')"), StatementKind::Write);
        assert_eq!(k("PRAGMA optimize"), StatementKind::Write);
        // sqlparser only takes strings and numbers as pragma values; what
        // it can't parse is unknown, which asks.
        assert_eq!(k("PRAGMA journal_mode = WAL"), StatementKind::Unknown);
        assert_eq!(k("SELECT * FROM t LIMIT 3"), StatementKind::Read);
    }
}
