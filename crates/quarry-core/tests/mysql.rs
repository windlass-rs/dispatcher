//! Quarry against a real MySQL and/or MariaDB. Skipped (passing) unless
//! `QUARRY_TEST_MYSQL_URL` or `QUARRY_TEST_MARIADB_URL` is set, e.g.
//! `mysql://root:root@127.0.0.1:3306/quarry`; every test runs against each
//! one set. Each test works in its own database and drops it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use quarry_core::Registry;
use quarry_core::engine::{self, Limits};
use quarry_core::{ConnectionFile, Engine, Options, Workspace, WorkspaceHandle};
use serde_json::{Value, json};
use windlass_core::action::{Caller, ErrorCode, Invocation};
use windlass_core::secrets::{MemorySecretStore, Secret, SecretStore};

const URL_ENVS: &[&str] = &["QUARRY_TEST_MYSQL_URL", "QUARRY_TEST_MARIADB_URL"];

fn user() -> Caller {
    Caller::Cli {
        client: "test".into(),
    }
}

fn agent() -> Caller {
    Caller::AgentCli {
        harness: "codex".into(),
    }
}

struct My {
    dir: tempfile::TempDir,
    registry: Arc<Registry>,
    store: Arc<MemorySecretStore>,
    /// The test's database.
    db: String,
    mariadb: bool,
}

impl My {
    fn workspace(&self) -> Workspace {
        Workspace::open(self.dir.path()).unwrap()
    }

    fn password(&self) -> Option<Secret> {
        self.store
            .get(&self.workspace().password_key("my"))
            .unwrap()
    }

    async fn run(
        &self,
        caller: Caller,
        action: &str,
        input: Value,
    ) -> Result<Value, windlass_core::action::ActionError> {
        self.registry
            .invoke(Invocation::new(action, input, caller))
            .await
    }

    async fn sql(&self, sql: &str) -> Value {
        self.run(
            user(),
            "query.run",
            json!({ "connection": "my", "sql": sql }),
        )
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    /// Waits a moment for no statement like `pattern` to be running.
    async fn assert_stopped(&self, pattern: &str) {
        let mut running = Value::Null;
        for _ in 0..40 {
            running = self
                .sql(&format!(
                    "SELECT count(*) FROM information_schema.PROCESSLIST WHERE INFO LIKE '{pattern}'"
                ))
                .await["result_sets"][0]["rows"][0][0]
                .clone();
            if running == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{running} statements like {pattern:?} are still running");
    }

    async fn drop_db(&self) {
        let _ = self
            .run(
                user(),
                "query.run",
                json!({ "connection": "my", "sql": format!("DROP DATABASE IF EXISTS {}", self.db) }),
            )
            .await;
    }
}

/// One fixture per URL set (MySQL, MariaDB); none to skip.
async fn setup(name: &str) -> Vec<My> {
    let mut out = Vec::new();
    for env in URL_ENVS {
        let Ok(raw) = std::env::var(env) else {
            eprintln!("skipping: {env} is not set");
            continue;
        };
        out.push(setup_one(name, &raw).await);
    }
    out
}

async fn setup_one(name: &str, raw: &str) -> My {
    let url = url::Url::parse(raw).expect("the test URL is a URL");
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::init(dir.path(), None).unwrap();
    workspace
        .write_connection(
            "my",
            &ConnectionFile {
                engine: Engine::Mysql,
                host: url.host_str().map(str::to_owned),
                port: url.port(),
                database: Some(url.path().trim_start_matches('/').to_owned())
                    .filter(|d| !d.is_empty()),
                user: Some(url.username().to_owned()).filter(|u| !u.is_empty()),
                path: None,
                sslmode: Some("prefer".into()),
                tags: vec![],
                neon: None,
            },
        )
        .unwrap();
    let store = Arc::new(MemorySecretStore::new());
    if let Some(password) = url.password() {
        store
            .set(&workspace.password_key("my"), &password.into())
            .unwrap();
    }
    let known = Arc::new(quarry_core::KnownWorkspaces::memory());
    known.add(&workspace).unwrap();
    let registry = quarry_core::build(Options {
        workspace: WorkspaceHandle::new(dir.path()),
        secrets: store.clone(),
        known,
        trust: common::trusted(&workspace),
        policy_file: None,
        audit: None,
        approvals: None,
    })
    .unwrap();
    let mut my = My {
        dir,
        registry,
        store,
        db: format!("quarry_test_{name}_{}", std::process::id()),
        mariadb: false,
    };
    let test = my
        .run(user(), "connection.test", json!({ "connection": "my" }))
        .await
        .unwrap();
    my.mariadb = test["server_version"].as_str().unwrap().contains("MariaDB");
    my.drop_db().await;
    my.sql(&format!(
        "CREATE DATABASE {d};
         CREATE TABLE {d}.teams (id int AUTO_INCREMENT PRIMARY KEY, name varchar(50) NOT NULL UNIQUE);
         CREATE TABLE {d}.users (
             id int AUTO_INCREMENT PRIMARY KEY,
             email varchar(100) NOT NULL,
             team_id int,
             score decimal(5, 2),
             active boolean DEFAULT true,
             meta json,
             avatar varbinary(16),
             FOREIGN KEY (team_id) REFERENCES {d}.teams (id)
         );
         CREATE INDEX users_email ON {d}.users (email);
         CREATE TABLE {d}.nums (i int PRIMARY KEY);
         INSERT INTO {d}.nums SELECT i FROM (
             WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000)
             SELECT i FROM n
         ) AS x;
         INSERT INTO {d}.teams (name) VALUES ('core'), ('web');
         INSERT INTO {d}.users (email, team_id, score, meta, avatar) VALUES
             ('ada@example.com', 1, 9.5, '{{\"a\": 1}}', UNHEX('FF00')),
             ('bob@example.com', 2, 7, NULL, NULL);",
        d = my.db
    ))
    .await;
    my
}

impl My {
    /// A billion rows: `nums` (1000 rows) cubed.
    fn huge(&self) -> String {
        format!(
            "SELECT a.i AS n FROM {d}.nums a, {d}.nums b, {d}.nums c",
            d = self.db
        )
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql_reads_writes_and_approvals() {
    for my in setup("rw").await {
        let d = my.db.clone();
        let test = my
            .run(agent(), "connection.test", json!({ "connection": "my" }))
            .await
            .unwrap();
        let version = test["server_version"].as_str().unwrap();
        assert!(
            version.starts_with("MySQL ") || version.contains("MariaDB"),
            "{version}"
        );
        assert_eq!(test["engine"], "mysql");
        assert_eq!(test["capabilities"]["server_row_limit"], "partial");
        assert_eq!(test["capabilities"]["read_only_session"], "yes");

        let out = my
            .run(
                agent(),
                "query.run",
                json!({ "connection": "my", "sql": format!("SELECT id, email, score, active, meta, avatar FROM {d}.users ORDER BY id") }),
            )
            .await
            .unwrap();
        assert_eq!(out["read_only"], true);
        let rows = &out["result_sets"][0]["rows"];
        assert_eq!(
            rows[0].as_array().unwrap()[..4],
            [json!(1), json!("ada@example.com"), json!("9.50"), json!(1)]
        );
        // MariaDB's JSON is LONGTEXT with a check.
        assert!(
            rows[0][4] == json!({ "a": 1 }) || rows[0][4] == json!("{\"a\": 1}"),
            "{}",
            rows[0][4]
        );
        assert_eq!(rows[0][5], "<2 bytes>");
        assert_eq!(rows[1][4], Value::Null);
        assert_eq!(out["result_sets"][0]["columns"][0]["data_type"], "INT");

        let err = my
            .run(
                agent(),
                "query.run",
                json!({ "connection": "my", "sql": format!("DELETE FROM {d}.users") }),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ApprovalRequired);

        // Functions and statements with side effects are unknown: agents
        // are asked, the user runs them read-write.
        for sql in [
            "SELECT SLEEP(1)",
            "SELECT BENCHMARK(10, MD5('a'))",
            "SELECT LOAD_FILE('/etc/passwd')",
            "SELECT GET_LOCK('quarry', 0)",
            "SELECT 1 /*!, SLEEP(1) */",
            "SELECT 1 /*M!, SLEEP(1) */",
            "SELECT 1 INTO OUTFILE '/tmp/quarry'",
            "SELECT 1 INTO @v",
            "LOAD DATA INFILE '/etc/passwd' INTO TABLE t",
            "SET GLOBAL max_connections = 1000",
            "KILL 1",
        ] {
            let err = my
                .run(
                    agent(),
                    "query.run",
                    json!({ "connection": "my", "sql": sql }),
                )
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::ApprovalRequired, "{sql}: {err}");
        }
        let lock = json!({ "connection": "my", "sql": "SELECT GET_LOCK('quarry', 0) AS l" });
        let out = my.run(user(), "query.run", lock).await.unwrap();
        assert_eq!(out["kind"], "unknown");
        assert_eq!(out["read_only"], false);
        assert_eq!(out["result_sets"][0]["rows"], json!([[1]]));

        // Were a write or DDL misclassified as a read, the read-only
        // session still refuses it.
        let connection = my.workspace().connection("my").unwrap();
        let limits = Limits {
            row_limit: 10,
            timeout: Duration::from_secs(10),
        };
        let password = my.password();
        for sql in [
            format!("INSERT INTO {d}.teams (name) VALUES ('x')"),
            format!("DROP TABLE {d}.users"),
            format!("CREATE TABLE {d}.sneaky (a int)"),
        ] {
            let mut db = engine::connect(
                &my.workspace(),
                &connection,
                password.as_ref(),
                true,
                limits,
            )
            .await
            .unwrap();
            let err = db.run(&sql, true, limits).await.unwrap_err();
            assert!(err.to_string().contains("READ ONLY"), "{sql}: {err}");
            db.close().await;
        }
        let count = my.sql(&format!("SELECT count(*) FROM {d}.users")).await;
        assert_eq!(count["result_sets"][0]["rows"][0][0], 2);

        let out = my.sql(&format!("UPDATE {d}.users SET score = 1")).await;
        assert_eq!(out["rows_affected"], 2);

        let empty = my
            .sql(&format!("SELECT email FROM {d}.users WHERE false"))
            .await;
        assert_eq!(empty["result_sets"][0]["columns"][0]["name"], "email");

        let limited = my
            .run(
                agent(),
                "query.run",
                json!({ "connection": "my", "sql": format!("SELECT id FROM {d}.users UNION ALL SELECT id FROM {d}.teams"), "limit": 3 }),
            )
            .await
            .unwrap();
        assert_eq!(limited["row_count"], 3);
        assert_eq!(limited["truncated"], true);
        let exact = my
            .run(
                agent(),
                "query.run",
                json!({ "connection": "my", "sql": format!("SELECT id FROM {d}.users;"), "limit": 2 }),
            )
            .await
            .unwrap();
        assert_eq!(exact["row_count"], 2);
        assert_eq!(
            exact["truncated"], false,
            "exactly the limit is not truncated"
        );

        // A read the server times out.
        let started = Instant::now();
        let slow = my
            .run(
                agent(),
                "query.run",
                json!({ "connection": "my", "sql": format!("SELECT sum(a.i * b.i + c.i) FROM {d}.nums a, {d}.nums b, {d}.nums c"), "timeout_ms": 500 }),
            )
            .await
            .unwrap_err();
        assert_eq!(slow.code, ErrorCode::Failed, "{slow}");
        assert!(slow.message.contains("500 ms"), "{slow}");
        assert!(started.elapsed() < Duration::from_secs(10));

        // A write past the deadline is killed, not left running.
        let started = Instant::now();
        let slow = my
            .run(
                user(),
                "query.run",
                json!({ "connection": "my", "sql": format!("UPDATE {d}.users SET score = SLEEP(3)"), "timeout_ms": 500 }),
            )
            .await
            .unwrap_err();
        assert_eq!(slow.code, ErrorCode::Failed, "{slow}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        my.assert_stopped("UPDATE%SLEEP(3)%").await;
        my.drop_db().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql_row_limits_stop_the_server() {
    for my in setup("limits").await {
        // Billions of rows: `sql_select_limit` stops the server.
        let started = Instant::now();
        let out = my
            .run(
                agent(),
                "query.run",
                json!({ "connection": "my", "sql": my.huge(), "limit": 3, "timeout_ms": 60000 }),
            )
            .await
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(out["row_count"], 3);
        assert_eq!(out["truncated"], true);

        // With its own, larger LIMIT the server keeps going: Quarry stops
        // reading and kills the connection.
        let started = Instant::now();
        let out = my
            .run(
                agent(),
                "query.run",
                json!({ "connection": "my", "sql": format!("{} LIMIT 1000000000", my.huge()), "limit": 3, "timeout_ms": 60000 }),
            )
            .await
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(out["row_count"], 3);
        assert_eq!(out["truncated"], true);
        my.assert_stopped("SELECT a.i AS n%LIMIT 1000000000").await;

        // Several statements share the limit, each capped on its own.
        let out = my
            .run(
                agent(),
                "query.run",
                json!({
                    "connection": "my",
                    "sql": format!("SHOW TABLES FROM {}; SELECT 'a;b' AS s; -- note;\n {}", my.db, my.huge()),
                    "limit": 6
                }),
            )
            .await
            .unwrap();
        assert_eq!(out["kind"], "read");
        let sets = out["result_sets"].as_array().unwrap();
        assert_eq!(sets.len(), 3, "{out}");
        assert_eq!(sets[0]["rows"].as_array().unwrap().len(), 3, "{out}");
        assert_eq!(sets[1]["rows"], json!([["a;b"]]));
        assert_eq!(sets[2]["columns"][0]["name"], "n");
        assert_eq!(sets[2]["rows"].as_array().unwrap().len(), 2);
        assert_eq!(out["row_count"], 6);
        assert_eq!(out["truncated"], true);

        // Under the limit, every statement runs and nothing is truncated.
        let out = my
            .run(
                agent(),
                "query.run",
                json!({ "connection": "my", "sql": "SELECT 1 AS a; SELECT 2 UNION ALL SELECT 3; WITH x AS (SELECT 4 AS d) SELECT * FROM x", "limit": 100 }),
            )
            .await
            .unwrap();
        assert_eq!(out["result_sets"].as_array().unwrap().len(), 3, "{out}");
        assert_eq!(out["row_count"], 4);
        assert_eq!(out["truncated"], false);

        // A failing statement reports the database's error.
        let err = my
            .run(
                agent(),
                "query.run",
                json!({ "connection": "my", "sql": format!("SELECT * FROM {}.missing", my.db) }),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Failed);
        assert!(err.message.contains("doesn't exist"), "{err}");
        my.drop_db().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql_schema_and_explain() {
    for my in setup("schema").await {
        let d = my.db.clone();
        let out = my
            .run(
                agent(),
                "schema.describe",
                json!({ "connection": "my", "schema": d, "table": "users" }),
            )
            .await
            .unwrap();
        let users = &out["tables"][0];
        assert_eq!(users["schema"], json!(d));
        assert_eq!(users["kind"], "table");
        assert_eq!(users["columns"][0]["name"], "id");
        assert_eq!(users["columns"][0]["primary_key"], true);
        assert_eq!(users["columns"][1]["nullable"], false);
        assert_eq!(users["columns"][3]["data_type"], "decimal(5,2)");
        let indexes = users["indexes"].as_array().unwrap();
        assert!(
            indexes
                .iter()
                .any(|i| i["name"] == "users_email" && i["columns"] == json!(["email"])),
            "{indexes:?}"
        );
        assert!(
            indexes
                .iter()
                .any(|i| i["name"] == "PRIMARY" && i["primary"] == true && i["unique"] == true)
        );
        assert_eq!(users["foreign_keys"][0]["references_table"], "teams");
        assert_eq!(users["foreign_keys"][0]["references_schema"], json!(d));
        assert_eq!(
            users["foreign_keys"][0]["references_columns"],
            json!(["id"])
        );
        let all = my
            .run(
                agent(),
                "schema.describe",
                json!({ "connection": "my", "schema": d }),
            )
            .await
            .unwrap();
        assert_eq!(all["tables"].as_array().unwrap().len(), 3);

        let plan = my
            .run(
                agent(),
                "query.explain",
                json!({ "connection": "my", "sql": format!("DELETE FROM {d}.users WHERE id = 1") }),
            )
            .await
            .unwrap();
        assert!(
            plan["plan"].is_object() || plan["plan"].is_array(),
            "{plan}"
        );
        assert!(!plan["text"].as_str().unwrap().is_empty(), "{plan}");
        let plan = my
            .run(
                agent(),
                "query.explain",
                json!({ "connection": "my", "sql": format!("SELECT * FROM {d}.users WHERE email = 'x'") }),
            )
            .await
            .unwrap();
        assert!(plan["plan"]["query_block"].is_object(), "{plan}");
        if !my.mariadb {
            assert!(
                plan["plan"]["query_block"]["cost_info"]["query_cost"].is_string(),
                "{plan}"
            );
            assert!(plan["text"].as_str().unwrap().contains("->"), "{plan}");
        }
        let count = my.sql(&format!("SELECT count(*) FROM {d}.users")).await;
        assert_eq!(
            count["result_sets"][0]["rows"][0][0], 2,
            "explain didn't run the delete"
        );
        my.drop_db().await;
    }
}
