//! Quarry's DuckDB engine against temp files and `:memory:`: read-only
//! sessions without external access, classification of what reaches
//! outside the database, row limits, the interrupt at the deadline,
//! `schema.describe` and `query.explain`. No service needed. The engine
//! tests need the C++ library (`--features duckdb`); classification is
//! sqlparser's and always runs.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use quarry_core::{Engine, StatementKind};

/// Tests that open DuckDB databases.
#[cfg(feature = "duckdb")]
mod engine_tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    use quarry_core::engine::{self, EngineError, Limits, Support};
    use quarry_core::{ConnectionFile, Options, Registry, Workspace, WorkspaceHandle};
    use serde_json::{Value, json};
    use windlass_core::action::{ActionError, Caller, ErrorCode, Invocation};
    use windlass_core::secrets::MemorySecretStore;

    fn user() -> Caller {
        Caller::Cli {
            client: "test".into(),
        }
    }

    fn agent() -> Caller {
        Caller::AgentCli {
            harness: "claude-code".into(),
        }
    }

    fn duckdb(path: &str, tags: &[&str]) -> ConnectionFile {
        ConnectionFile {
            engine: Engine::Duckdb,
            host: None,
            port: None,
            database: None,
            user: None,
            path: Some(path.into()),
            sslmode: None,
            tags: tags.iter().map(|t| (*t).to_owned()).collect(),
            neon: None,
        }
    }

    struct Fixture {
        dir: tempfile::TempDir,
        workspace: Workspace,
        registry: Arc<Registry>,
    }

    impl Fixture {
        async fn run(
            &self,
            caller: Caller,
            action: &str,
            input: Value,
        ) -> Result<Value, ActionError> {
            self.registry
                .invoke(Invocation::new(action, input, caller))
                .await
        }

        async fn sql(&self, caller: Caller, sql: &str) -> Result<Value, ActionError> {
            self.run(
                caller,
                "query.run",
                json!({ "connection": "local", "sql": sql }),
            )
            .await
        }
    }

    async fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::init(dir.path(), Some("duck")).unwrap();
        workspace
            .write_connection("local", &duckdb("app.duckdb", &["dev"]))
            .unwrap();
        workspace
            .write_connection("live", &duckdb("app.duckdb", &["prod"]))
            .unwrap();
        workspace
            .write_connection("mem", &duckdb(":memory:", &[]))
            .unwrap();
        let known = Arc::new(quarry_core::KnownWorkspaces::memory());
        known.add(&workspace).unwrap();
        let registry = quarry_core::build(Options {
            workspace: WorkspaceHandle::new(dir.path()),
            secrets: Arc::new(MemorySecretStore::new()),
            known,
            trust: Arc::new(quarry_core::ConnectionTrust::memory()),
            policy_file: None,
            audit: None,
            approvals: None,
        })
        .unwrap();
        let f = Fixture {
            dir,
            workspace,
            registry,
        };
        f.sql(
            user(),
            "CREATE TABLE teams (id INTEGER PRIMARY KEY, name VARCHAR NOT NULL UNIQUE);
             CREATE TABLE users (
                 id INTEGER PRIMARY KEY,
                 email VARCHAR NOT NULL,
                 team_id INTEGER REFERENCES teams (id),
                 score DOUBLE DEFAULT 0
             );
             CREATE INDEX users_email ON users (email);
             INSERT INTO teams VALUES (1, 'core'), (2, 'web');
             INSERT INTO users VALUES (1, 'ada@example.com', 1, 9.5), (2, 'bob@example.com', 2, 7),
                 (3, 'cy@example.com', 1, NULL);",
        )
        .await
        .unwrap();
        f
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reads_run_for_agents_and_return_typed_rows() {
        let f = fixture().await;
        let out = f
            .sql(
                agent(),
                "SELECT id, email, score, score IS NULL AS missing, 12345678901234::HUGEINT AS big \
                 FROM users ORDER BY id",
            )
            .await
            .unwrap();
        assert_eq!(out["kind"], "read");
        assert_eq!(out["read_only"], true);
        let set = &out["result_sets"][0];
        let types: Vec<&str> = set["columns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["data_type"].as_str().unwrap())
            .collect();
        assert_eq!(types[..4], ["INTEGER", "VARCHAR", "DOUBLE", "BOOLEAN"]);
        assert_eq!(
            set["rows"][0],
            json!([1, "ada@example.com", 9.5, false, "12345678901234"])
        );
        assert_eq!(set["rows"][2][2], Value::Null);
        assert_eq!(out["row_count"], 3);

        // Writes return what they changed.
        let out = f
            .sql(user(), "UPDATE users SET score = 1 WHERE team_id = 1")
            .await
            .unwrap();
        assert_eq!(out["kind"], "write");
        assert_eq!(out["rows_affected"], 2);
        let out = f
            .sql(
                user(),
                "INSERT INTO teams VALUES (3, 'ops') RETURNING id, name",
            )
            .await
            .unwrap();
        assert_eq!(out["result_sets"][0]["rows"], json!([[3, "ops"]]));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agents_are_asked_for_writes_and_for_what_reaches_outside() {
        let f = fixture().await;
        // No broker: an ask fails at once with approval_required.
        for sql in [
            "INSERT INTO teams VALUES (9, 'x')",
            "DROP TABLE users",
            "SELECT * FROM read_csv('/etc/hosts')",
            "SELECT * FROM 'data.csv'",
            "SELECT * FROM \"https://example.com/x.parquet\"",
            "COPY users TO 'out.csv'",
            "ATTACH 'other.duckdb' AS other",
            "INSTALL httpfs",
            "LOAD httpfs",
            "SELECT getenv('HOME')",
            "PRAGMA enable_profiling",
            "SET threads = 1",
        ] {
            let e = f.sql(agent(), sql).await.unwrap_err();
            assert_eq!(e.code, ErrorCode::ApprovalRequired, "{sql}: {}", e.message);
        }
        // Prod asks for reads too.
        let e = f
            .run(
                agent(),
                "query.run",
                json!({ "connection": "live", "sql": "SELECT 1" }),
            )
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::ApprovalRequired);
        // Introspection reads.
        for sql in [
            "PRAGMA table_info('users')",
            "PRAGMA show_tables",
            "DESCRIBE users",
            "SHOW TABLES",
            "FROM users SELECT email",
        ] {
            let out = f
                .sql(agent(), sql)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
            assert_eq!(out["kind"], "read", "{sql}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn read_sessions_are_read_only_without_external_access() {
        let f = fixture().await;
        let connection = f.workspace.connection("local").unwrap();
        let limits = Limits {
            row_limit: 100,
            timeout: Duration::from_secs(10),
        };
        let mut db = engine::connect(&f.workspace, &connection, None, true, limits)
            .await
            .unwrap();
        // A write the classifier missed still fails.
        let e = db
            .run("INSERT INTO teams VALUES (5, 'x')", true, limits)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("read-only"), "{e}");
        // So does reading a file, or turning external access back on.
        std::fs::write(f.dir.path().join("data.csv"), "a\n1\n").unwrap();
        let csv = f.dir.path().join("data.csv").display().to_string();
        for sql in [
            format!("SELECT * FROM read_csv('{csv}')"),
            format!("SELECT * FROM '{csv}'"),
            "SET enable_external_access = true".to_owned(),
            "INSTALL httpfs".to_owned(),
        ] {
            let e = db.run(&sql, true, limits).await.unwrap_err();
            assert!(matches!(e, EngineError::Database(_)), "{sql}: {e}");
        }
        db.close().await;
        // A read-write session (an approved script) may read the file.
        let mut db = engine::connect(&f.workspace, &connection, None, false, limits)
            .await
            .unwrap();
        let out = db
            .run(&format!("SELECT * FROM read_csv('{csv}')"), false, limits)
            .await
            .unwrap();
        assert_eq!(out.result_sets[0].rows, vec![vec![json!(1)]]);
        db.close().await;
    }

    /// An agent's write (a session grant, or a user rule that lets it
    /// through) runs without external access too: the classifier's lists
    /// are not the only thing between a "write" and the user's files.
    #[tokio::test(flavor = "multi_thread")]
    async fn agents_writes_run_without_external_access() {
        let f = fixture().await;
        let connection = f.workspace.connection("local").unwrap();
        let limits = Limits {
            row_limit: 100,
            timeout: Duration::from_secs(10),
        };
        std::fs::write(f.dir.path().join("data.csv"), "a\n1\n").unwrap();
        let csv = f.dir.path().join("data.csv").display().to_string();
        let out_csv = f.dir.path().join("out.csv").display().to_string();
        let mut db =
            engine::connect_sandboxed(&f.workspace, &connection, None, false, true, limits)
                .await
                .unwrap();
        // It writes the database...
        db.run("INSERT INTO teams VALUES (7, 'sandboxed')", false, limits)
            .await
            .unwrap();
        // ...but reaches no file, URL or extension, and can't turn that back on.
        for sql in [
            format!("INSERT INTO teams SELECT 8, a::VARCHAR FROM read_csv('{csv}')"),
            format!("INSERT INTO teams SELECT 9, a::VARCHAR FROM '{csv}'"),
            format!("COPY teams TO '{out_csv}'"),
            "SET enable_external_access = true".to_owned(),
            "SET autoload_known_extensions = true".to_owned(),
            "INSTALL httpfs".to_owned(),
        ] {
            let e = db.run(&sql, false, limits).await.unwrap_err();
            assert!(matches!(e, EngineError::Database(_)), "{sql}: {e}");
        }
        db.close().await;
        assert!(!f.dir.path().join("out.csv").exists());

        // Through the registry: a user rule lets every agent call on
        // `local` through; DuckDB still refuses what reaches outside.
        let policy = f.dir.path().join("policy.toml");
        std::fs::write(
            &policy,
            "[[rule]]\nid = \"all\"\nconnection = \"local\"\ndecision = \"allow\"\n",
        )
        .unwrap();
        let known = Arc::new(quarry_core::KnownWorkspaces::memory());
        known.add(&f.workspace).unwrap();
        let registry = quarry_core::build(Options {
            workspace: WorkspaceHandle::new(f.dir.path()),
            secrets: Arc::new(MemorySecretStore::new()),
            known,
            trust: Arc::new(quarry_core::ConnectionTrust::memory()),
            policy_file: Some(policy),
            audit: None,
            approvals: None,
        })
        .unwrap();
        let run = |caller: Caller, sql: String| {
            registry.invoke(Invocation::new(
                "query.run",
                json!({ "connection": "local", "sql": sql }),
                caller,
            ))
        };
        let e = run(agent(), format!("COPY teams TO '{out_csv}'"))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Failed, "{e:?}");
        assert!(!f.dir.path().join("out.csv").exists());
        run(agent(), "INSERT INTO teams VALUES (10, 'agent')".to_owned())
            .await
            .unwrap();
        // The user's own writes keep it.
        run(user(), format!("COPY teams TO '{out_csv}'"))
            .await
            .unwrap();
        assert!(f.dir.path().join("out.csv").exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn row_limits_and_timeouts() {
        let f = fixture().await;
        let out = f
            .run(
                agent(),
                "query.run",
                json!({ "connection": "mem", "sql": "SELECT * FROM range(1000000); SELECT 2", "limit": 10 }),
            )
            .await
            .unwrap();
        assert_eq!(out["row_count"], 10);
        assert_eq!(out["truncated"], true);
        assert_eq!(out["result_sets"].as_array().unwrap().len(), 1);
        let out = f
            .run(
                agent(),
                "query.run",
                json!({ "connection": "mem", "sql": "SELECT 1 AS a; SELECT 2 AS b", "limit": 10 }),
            )
            .await
            .unwrap();
        assert_eq!(out["truncated"], false);
        assert_eq!(out["result_sets"][1]["rows"], json!([[2]]));

        // The interrupt stops a long statement at the deadline.
        let started = std::time::Instant::now();
        let e = f
            .run(
                agent(),
                "query.run",
                json!({
                    "connection": "mem",
                    "sql": "SELECT count(*) FROM range(100000000) a, range(100000) b",
                    "timeout_ms": 300
                }),
            )
            .await
            .unwrap_err();
        assert!(e.message.contains("did not finish within 300 ms"), "{e:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn describe_explain_and_capabilities() {
        let f = fixture().await;
        let out = f
            .run(agent(), "schema.describe", json!({ "connection": "local" }))
            .await
            .unwrap();
        let tables = out["tables"].as_array().unwrap();
        let names: Vec<&str> = tables.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["teams", "users"]);
        let users = &tables[1];
        assert_eq!(users["schema"], "main");
        assert_eq!(users["columns"][0]["name"], "id");
        assert_eq!(users["columns"][0]["primary_key"], true);
        assert_eq!(users["columns"][1]["nullable"], false);
        assert_eq!(users["columns"][3]["default"], "0");
        assert_eq!(users["foreign_keys"][0]["references_table"], "teams");
        assert_eq!(users["foreign_keys"][0]["columns"], json!(["team_id"]));
        assert_eq!(
            users["foreign_keys"][0]["references_columns"],
            json!(["id"])
        );
        let indexes: Vec<&str> = users["indexes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["name"].as_str().unwrap())
            .collect();
        assert!(indexes.contains(&"users_email"), "{indexes:?}");
        let filtered = f
            .run(
                agent(),
                "schema.describe",
                json!({ "connection": "local", "table": "teams" }),
            )
            .await
            .unwrap();
        assert_eq!(filtered["tables"].as_array().unwrap().len(), 1);

        let plan = f
            .run(
                agent(),
                "query.explain",
                json!({ "connection": "local", "sql": "SELECT * FROM users WHERE id = 1" }),
            )
            .await
            .unwrap();
        assert_eq!(plan["kind"], "read");
        assert!(plan["text"].as_str().unwrap().contains("users"), "{plan}");
        assert!(!plan["plan"].is_null());

        let test = f
            .run(agent(), "connection.test", json!({ "connection": "local" }))
            .await
            .unwrap();
        assert!(
            test["server_version"]
                .as_str()
                .unwrap()
                .starts_with("DuckDB v")
        );
        assert_eq!(test["capabilities"]["read_only_session"], "yes");
        assert_eq!(test["capabilities"]["branches"], "no");
        assert_eq!(Engine::Duckdb.capabilities().server_row_limit, Support::Yes);
    }
}

#[test]
fn classification() {
    let k = |sql| quarry_core::classify(Engine::Duckdb, sql).kind;
    for sql in [
        "SELECT * FROM t",
        "FROM t SELECT a",
        "SELECT * FROM range(10)",
        "WITH x AS (SELECT 1) SELECT * FROM x",
        "SELECT * FROM main.t",
        "DESCRIBE t",
        "PRAGMA table_info('t')",
        "SELECT list_value(1, 2), {'a': 1}",
    ] {
        assert_eq!(k(sql), StatementKind::Read, "{sql}");
    }
    assert_eq!(k("INSERT INTO t VALUES (1)"), StatementKind::Write);
    assert_eq!(k("CREATE TABLE t (a INT)"), StatementKind::Ddl);
    for (sql, function) in [
        ("SELECT * FROM read_csv('/etc/passwd')", "read_csv"),
        ("SELECT * FROM read_csv_auto('x.csv')", "read_csv_auto"),
        (
            "SELECT * FROM read_parquet('s3://b/x.parquet')",
            "read_parquet",
        ),
        ("SELECT * FROM read_json('https://x/y.json')", "read_json"),
        ("SELECT * FROM glob('*')", "glob"),
        ("SELECT getenv('AWS_SECRET_ACCESS_KEY')", "getenv"),
        ("SELECT * FROM query('DELETE FROM t')", "query"),
        ("SELECT * FROM sqlite_scan('x.db', 't')", "sqlite_scan"),
        (
            "SELECT * FROM postgres_scan('dbname=x', 'public', 't')",
            "postgres_scan",
        ),
        ("SELECT * FROM duckdb_secrets()", "duckdb_secrets"),
        (
            "CREATE TABLE t AS SELECT * FROM read_parquet('x.parquet')",
            "read_parquet",
        ),
    ] {
        let c = quarry_core::classify(Engine::Duckdb, sql);
        assert_eq!(c.kind, StatementKind::Unknown, "{sql}");
        assert_eq!(c.functions, vec![function], "{sql}");
    }
    for sql in [
        "SELECT * FROM 'data.csv'",
        "SELECT * FROM \"/etc/passwd\"",
        "SELECT * FROM \"s3://bucket/x.parquet\"",
        "SELECT * FROM data.csv",
        "COPY t TO 'out.parquet' (FORMAT parquet)",
        "COPY t FROM 'in.csv'",
        "COPY (SELECT 1) TO 'x.csv'",
        "ATTACH 'x.duckdb' AS x",
        "DETACH x",
        "INSTALL httpfs",
        "LOAD httpfs",
        "CREATE SECRET s (TYPE s3, KEY_ID 'k', SECRET 's')",
        "PRAGMA enable_external_access",
        "SET enable_external_access = true",
        "EXPORT DATABASE 'dir'",
        "CALL checkpoint()",
    ] {
        assert_eq!(k(sql), StatementKind::Unknown, "{sql}");
    }
}

/// Without the feature, a DuckDB connection says how to get the engine.
#[cfg(not(feature = "duckdb"))]
#[tokio::test]
async fn without_the_feature_connections_say_how_to_get_it() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = quarry_core::Workspace::init(dir.path(), Some("duck")).unwrap();
    let file = quarry_core::ConnectionFile {
        engine: Engine::Duckdb,
        host: None,
        port: None,
        database: None,
        user: None,
        path: Some(":memory:".into()),
        sslmode: None,
        tags: vec![],
        neon: None,
    };
    workspace.write_connection("lake", &file).unwrap();
    let connection = workspace.connection("lake").unwrap();
    let limits = quarry_core::engine::Limits {
        row_limit: 10,
        timeout: std::time::Duration::from_secs(5),
    };
    let e = quarry_core::engine::connect(&workspace, &connection, None, true, limits)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("--features duckdb"), "{e}");
}
