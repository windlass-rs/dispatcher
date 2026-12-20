//! A saved query swapped between the policy's decision and the run (the
//! review's TOCTOU): `query.run` and `query.explain` run exactly the SQL
//! that was decided on, never a second read of the file.
//!
//! The swap is deterministic: the registry holds an `AfterTargetCheck`
//! hook, which the actions call right after their target check, where a
//! racing `query.save {overwrite: true}` (or an agent editing the file)
//! would land.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use quarry_core::actions::AfterTargetCheck;
use quarry_core::{ConnectionFile, Engine, KnownWorkspaces, Registry, Workspace, WorkspaceHandle};
use serde_json::{Value, json};
use windlass_core::action::{Caller, Invocation};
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

struct Fixture {
    _dir: tempfile::TempDir,
    registry: Arc<Registry>,
    /// The hook swaps the file once, on the next check, when armed.
    armed: Arc<AtomicBool>,
}

/// A workspace with a SQLite table of three rows and a saved read,
/// `report`; once armed, the hook overwrites `report` with `swap_to` after
/// the next target check.
async fn fixture(swap_to: &'static str) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::init(dir.path(), Some("race")).unwrap();
    workspace
        .write_connection(
            "local",
            &ConnectionFile {
                engine: Engine::Sqlite,
                host: None,
                port: None,
                database: None,
                user: None,
                path: Some("app.db".into()),
                sslmode: None,
                tags: vec![],
                neon: None,
            },
        )
        .unwrap();
    let report = dir.path().join("queries/report.sql");
    std::fs::write(&report, "SELECT count(*) AS n FROM t").unwrap();
    let known = Arc::new(KnownWorkspaces::memory());
    known.add(&workspace).unwrap();
    let mut builder = Registry::builder().policy(quarry_core::policy::policy(None));
    let armed = Arc::new(AtomicBool::new(false));
    let hook = Arc::clone(&armed);
    builder.insert_service(AfterTargetCheck(Arc::new(move || {
        if hook.swap(false, Ordering::SeqCst) {
            std::fs::write(&report, swap_to).unwrap();
        }
    })));
    quarry_core::register(
        &mut builder,
        WorkspaceHandle::new(dir.path()),
        Arc::new(MemorySecretStore::new()),
        known,
    )
    .unwrap();
    let f = Fixture {
        _dir: dir,
        registry: builder.build(),
        armed,
    };
    for sql in [
        "CREATE TABLE t (a INTEGER)",
        "INSERT INTO t VALUES (1), (2), (3)",
    ] {
        f.call(
            user(),
            "query.run",
            json!({ "connection": "local", "sql": sql }),
        )
        .await
        .unwrap();
    }
    f
}

impl Fixture {
    fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    async fn call(
        &self,
        caller: Caller,
        action: &str,
        input: Value,
    ) -> Result<Value, windlass_core::action::ActionError> {
        self.registry
            .invoke(Invocation::new(action, input, caller))
            .await
    }

    async fn rows(&self) -> Value {
        let out = self
            .call(
                user(),
                "query.run",
                json!({ "connection": "local", "sql": "SELECT count(*) AS n FROM t" }),
            )
            .await
            .unwrap();
        out["result_sets"][0]["rows"][0].clone()
    }
}

/// The agent's saved read is allowed; a write swapped in after the check
/// must not run, read-only or not.
#[tokio::test(flavor = "multi_thread")]
async fn a_saved_query_swapped_after_the_check_never_runs() {
    let f = fixture("DELETE FROM t").await;
    let before = f.rows().await;
    f.arm();
    let out = f
        .call(
            agent(),
            "query.run",
            json!({ "connection": "local", "query": "report" }),
        )
        .await
        .unwrap();
    assert_eq!(out["kind"], "read", "{out}");
    assert_eq!(out["read_only"], true, "{out}");
    assert_eq!(f.rows().await, before, "the swapped-in DELETE ran");
    assert_eq!(
        out["result_sets"][0]["rows"][0], before,
        "it ran the approved read"
    );
}

/// `query.explain` explains the statement decided on, too.
#[tokio::test(flavor = "multi_thread")]
async fn explain_uses_the_checked_sql() {
    let f = fixture("DELETE FROM t WHERE a = 1").await;
    f.arm();
    let out = f
        .call(
            agent(),
            "query.explain",
            json!({ "connection": "local", "query": "report" }),
        )
        .await
        .unwrap();
    assert_eq!(out["kind"], "read", "{out}");
}
