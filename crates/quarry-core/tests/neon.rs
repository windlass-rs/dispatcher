//! Neon branches through Quarry's actions, against a fake Neon API
//! (wiremock, `common/neon.rs`): the API calls, what the connection file
//! becomes, the API key kept out of files, outputs and the audit log, and
//! the default branch out of agents' reach. The live test needs
//! `QUARRY_TEST_NEON_API_KEY` and `QUARRY_TEST_NEON_PROJECT`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::neon::{API_KEY, FakeNeon, PROJECT, URI_PASSWORD};
use quarry_core::neon::NeonApi;
use quarry_core::workspace::NeonConfig;
use quarry_core::{ApprovalBroker, ConnectionFile, Engine, Registry, Workspace, WorkspaceHandle};
use serde_json::{Value, json};
use windlass_core::action::{ActionError, ApprovalDecision, Caller, ErrorCode, Invocation};
use windlass_core::secrets::{MemorySecretStore, Secret, SecretStore};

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

pub fn neon_connection(project: &str, tags: &[&str]) -> ConnectionFile {
    ConnectionFile {
        engine: Engine::Postgres,
        host: Some("ep-main.neon.tech".into()),
        port: None,
        database: Some("app".into()),
        user: Some("app".into()),
        path: None,
        sslmode: Some("require".into()),
        tags: tags.iter().map(|t| (*t).to_owned()).collect(),
        neon: Some(NeonConfig {
            project_id: project.into(),
            branch: None,
        }),
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    workspace: Workspace,
    registry: Arc<Registry>,
    broker: ApprovalBroker,
    audit: std::path::PathBuf,
    sink: Arc<windlass_core::file_audit::FileAudit>,
    fake: FakeNeon,
    _server: wiremock::MockServer,
}

async fn fixture() -> Fixture {
    let (server, fake) = FakeNeon::start().await;
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::init(dir.path(), Some("neon")).unwrap();
    workspace
        .write_connection("app", &neon_connection(PROJECT, &["prod"]))
        .unwrap();
    workspace
        .write_connection("scratch", &neon_connection(PROJECT, &[]))
        .unwrap();
    workspace
        .write_connection("nokey", &neon_connection(PROJECT, &[]))
        .unwrap();
    let secrets = Arc::new(MemorySecretStore::new());
    for name in ["app", "scratch"] {
        secrets
            .set(&workspace.neon_api_key(name), &Secret::new(API_KEY))
            .unwrap();
    }
    let known = Arc::new(quarry_core::KnownWorkspaces::memory());
    known.add(&workspace).unwrap();
    let audit = dir.path().join("state/audit.jsonl");
    let sink = Arc::new(quarry_core::audit::file_audit(&audit).unwrap());
    let broker = ApprovalBroker::interactive();
    let mut builder = Registry::builder()
        .policy(quarry_core::policy::policy(None))
        .approvals(broker.clone())
        .shared_audit(sink.clone());
    builder.insert_service(NeonApi::new(server.uri()));
    builder.insert_service_arc(common::trusted(&workspace));
    quarry_core::register(
        &mut builder,
        WorkspaceHandle::new(dir.path()),
        secrets,
        known,
    )
    .unwrap();
    Fixture {
        dir,
        workspace,
        registry: builder.build(),
        broker,
        audit,
        sink,
        fake,
        _server: server,
    }
}

impl Fixture {
    async fn run(&self, caller: Caller, action: &str, input: Value) -> Result<Value, ActionError> {
        self.registry
            .invoke(Invocation::new(action, input, caller))
            .await
    }

    /// Runs the call, answering its approval (if any) with `answer`; the
    /// rule that asked, if one did.
    async fn answered(
        &self,
        caller: Caller,
        action: &str,
        input: Value,
        answer: ApprovalDecision,
    ) -> (Option<String>, Result<Value, ActionError>) {
        let call = {
            let registry = Arc::clone(&self.registry);
            let action = action.to_owned();
            tokio::spawn(async move {
                registry
                    .invoke(Invocation::new(action, input, caller))
                    .await
            })
        };
        let mut asked = None;
        for _ in 0..1000 {
            if call.is_finished() {
                break;
            }
            if let Some(p) = self.broker.pending().into_iter().next() {
                asked = p.context.as_ref().map(|c| c.rule.clone());
                self.broker
                    .respond(
                        self.registry.events(),
                        &p.approval_id,
                        answer,
                        None,
                        &user(),
                    )
                    .unwrap();
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        (asked, call.await.unwrap())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_users_branch_workflow() {
    let f = fixture().await;
    let list = f
        .run(user(), "branch.list", json!({ "connection": "app" }))
        .await
        .unwrap();
    assert_eq!(list["project_id"], PROJECT);
    let current: Vec<&str> = list["branches"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["current"] == true)
        .map(|b| b["name"].as_str().unwrap())
        .collect();
    assert_eq!(current, ["main"], "no [neon] branch: the default one");

    // From the connection's branch, as of a point in time.
    let created = f
        .run(
            user(),
            "branch.create",
            json!({ "connection": "app", "name": "yesterday", "at": "2026-12-18T09:00:00Z" }),
        )
        .await
        .unwrap();
    assert_eq!(created["branch"]["id"], "br-yesterday");
    assert_eq!(created["parent"], "main");
    assert_eq!(created["host"], "ep-br-yesterday.neon.tech");
    assert!(!created.to_string().contains(URI_PASSWORD));
    let (_, _, body) = f
        .fake
        .requests
        .lock()
        .unwrap()
        .iter()
        .find(|(m, ..)| m == "POST")
        .cloned()
        .unwrap();
    assert_eq!(
        body,
        json!({
            "branch": { "name": "yesterday", "parent_id": "br-main-1",
                        "parent_timestamp": "2026-12-18T09:00:00Z" },
            "endpoints": [{ "type": "read_write" }]
        })
    );
    // From another parent, at an LSN.
    f.run(
        user(),
        "branch.create",
        json!({ "connection": "app", "name": "at-lsn", "parent": "dev", "at": "0/1F2A3B8" }),
    )
    .await
    .unwrap();
    let last = f.fake.requests.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.2["branch"]["parent_id"], "br-dev-2");
    assert_eq!(last.2["branch"]["parent_lsn"], "0/1F2A3B8");

    // Point a connection at it: host and [neon] branch change, nothing else.
    let used = f
        .run(
            user(),
            "connection.use_branch",
            json!({ "connection": "scratch", "branch": "yesterday" }),
        )
        .await
        .unwrap();
    assert_eq!(used["host"], "ep-br-yesterday.neon.tech");
    assert_eq!(used["path"], "connections/scratch.toml");
    let scratch = f.workspace.connection("scratch").unwrap().file;
    assert_eq!(scratch.host.as_deref(), Some("ep-br-yesterday.neon.tech"));
    assert_eq!(
        scratch.neon.as_ref().unwrap().branch.as_deref(),
        Some("br-yesterday")
    );
    assert_eq!(scratch.database.as_deref(), Some("app"));
    let list = f
        .run(user(), "branch.list", json!({ "connection": "scratch" }))
        .await
        .unwrap();
    let current: Vec<&str> = list["branches"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["current"] == true)
        .map(|b| b["name"].as_str().unwrap())
        .collect();
    assert_eq!(current, ["yesterday"]);
    // The new host came from the Neon API for the connection's own
    // project: the connection stays trusted, so agents still get its key.
    f.run(agent(), "branch.list", json!({ "connection": "scratch" }))
        .await
        .unwrap();

    // Reset to the parent, then delete (by id).
    let reset = f
        .run(
            user(),
            "branch.reset",
            json!({ "connection": "app", "branch": "yesterday" }),
        )
        .await
        .unwrap();
    assert_eq!(reset["branch"]["name"], "yesterday");
    let last = f.fake.requests.lock().unwrap().last().cloned().unwrap();
    assert_eq!(
        (last.1.as_str(), &last.2),
        (
            "/projects/p-1/branches/br-yesterday/restore",
            &json!({ "source_branch_id": "br-main-1" })
        )
    );
    f.run(
        user(),
        "branch.delete",
        json!({ "connection": "app", "branch": "br-yesterday" }),
    )
    .await
    .unwrap();
    assert!(!f.fake.names().contains(&"yesterday".to_owned()));

    // The root branch has no parent to reset from.
    let e = f
        .run(
            user(),
            "branch.reset",
            json!({ "connection": "app", "branch": "main" }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidInput, "{e:?}");

    // connection.list says a key is stored, and never shows it.
    let list = f.run(user(), "connection.list", json!({})).await.unwrap();
    let app = &list["connections"][0];
    assert_eq!(app["neon"]["project_id"], PROJECT);
    assert_eq!(app["neon_api_key_stored"], true);
    assert_eq!(list["connections"][1]["name"], "nokey");
    assert!(list["connections"][1].get("neon_api_key_stored").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_api_key_stays_secret() {
    let f = fixture().await;
    // Set by the user, through secret.set, masked in the audit log.
    f.run(
        user(),
        "secret.set",
        json!({ "connection": "nokey", "value": "neon-key-OTHER", "kind": "neon_api_key" }),
    )
    .await
    .unwrap();
    // A wrong key: the API's message, never the key.
    let e = f
        .run(user(), "branch.list", json!({ "connection": "nokey" }))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Failed);
    assert!(e.message.contains("authentication failed"), "{e:?}");
    assert!(!e.message.contains("neon-key-OTHER"));
    // No key at all.
    f.run(
        user(),
        "secret.delete",
        json!({ "connection": "nokey", "kind": "neon_api_key" }),
    )
    .await
    .unwrap();
    let e = f
        .run(user(), "branch.list", json!({ "connection": "nokey" }))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidInput);
    assert!(e.message.contains("--neon-api-key"), "{e:?}");
    // Not a Neon connection.
    f.workspace
        .write_connection(
            "plain",
            &ConnectionFile {
                neon: None,
                ..neon_connection(PROJECT, &[])
            },
        )
        .unwrap();
    let e = f
        .run(
            user(),
            "secret.set",
            json!({ "connection": "plain", "value": "x", "kind": "neon_api_key" }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidInput);
    let e = f
        .run(user(), "branch.list", json!({ "connection": "plain" }))
        .await
        .unwrap_err();
    assert!(e.message.contains("no [neon] block"), "{e:?}");
    // Agents never set it.
    let e = f
        .run(
            agent(),
            "secret.set",
            json!({ "connection": "nokey", "value": "x", "kind": "neon_api_key" }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Denied);

    f.sink.flush();
    let log = std::fs::read_to_string(&f.audit).unwrap();
    assert!(log.contains("secret.set"));
    assert!(!log.contains("neon-key-OTHER"), "{log}");
    assert!(!log.contains(API_KEY));
    for file in std::fs::read_dir(f.dir.path().join("connections")).unwrap() {
        let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
        assert!(!text.contains("neon-key"), "{text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_never_delete_or_reset_the_default_branch() {
    // A fresh process: the policy doesn't know yet which branch is the
    // default, so it asks; the action checks with the API and refuses.
    let f = fixture().await;
    let (asked, result) = f
        .answered(
            agent(),
            "branch.delete",
            json!({ "connection": "scratch", "branch": "main" }),
            ApprovalDecision::AllowOnce,
        )
        .await;
    assert_eq!(asked.as_deref(), Some("builtin:branches"));
    let e = result.unwrap_err();
    assert_eq!(e.code, ErrorCode::Denied, "{e:?}");
    assert!(e.message.contains("agents can never"), "{e:?}");
    // Protected branches neither.
    let (asked, result) = f
        .answered(
            agent(),
            "branch.reset",
            json!({ "connection": "scratch", "branch": "staging" }),
            ApprovalDecision::AllowOnce,
        )
        .await;
    assert_eq!(asked.as_deref(), Some("builtin:branches"));
    let e = result.unwrap_err();
    assert!(e.message.contains("protected"), "{e:?}");
    // Now the process has seen the list: the policy denies before asking,
    // by name or by id.
    for (action, branch) in [("branch.delete", "main"), ("branch.reset", "br-main-1")] {
        let (asked, result) = f
            .answered(
                agent(),
                action,
                json!({ "connection": "scratch", "branch": branch }),
                ApprovalDecision::AllowOnce,
            )
            .await;
        assert_eq!(asked, None, "{action} {branch}");
        let e = result.unwrap_err();
        assert_eq!(e.code, ErrorCode::Denied);
        assert!(e.message.contains("default branch"), "{e:?}");
    }
    assert!(f.fake.names().contains(&"main".to_owned()));
    let changes = f
        .fake
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, p, _)| m == "DELETE" || p.ends_with("/restore"))
        .count();
    assert_eq!(changes, 0, "nothing reached the API");
    // The user may (Neon itself refuses to delete the default branch).
    let e = f
        .run(
            user(),
            "branch.delete",
            json!({ "connection": "scratch", "branch": "main" }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidInput, "{e:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_delete_what_they_created_in_this_session() {
    let f = fixture().await;
    let (asked, created) = f
        .answered(
            agent(),
            "branch.create",
            json!({ "connection": "scratch", "name": "try-index" }),
            ApprovalDecision::AllowOnce,
        )
        .await;
    assert_eq!(asked.as_deref(), Some("builtin:branch-create"));
    created.unwrap();
    // The same caller: no question. Another caller: asked every time.
    let (asked, result) = f
        .answered(
            Caller::Mcp {
                client: "cursor".into(),
            },
            "branch.reset",
            json!({ "connection": "scratch", "branch": "try-index" }),
            ApprovalDecision::Deny,
        )
        .await;
    assert_eq!(asked.as_deref(), Some("builtin:branches"));
    assert_eq!(result.unwrap_err().code, ErrorCode::Denied);
    // Repointing the connection asks, even to the caller's own branch: it
    // changes what every later call on it touches.
    let (asked, result) = f
        .answered(
            agent(),
            "connection.use_branch",
            json!({ "connection": "scratch", "branch": "br-try-index" }),
            ApprovalDecision::AllowOnce,
        )
        .await;
    assert_eq!(asked.as_deref(), Some("builtin:use-branch"));
    result.unwrap();
    let (asked, result) = f
        .answered(
            agent(),
            "branch.delete",
            json!({ "connection": "scratch", "branch": "try-index" }),
            ApprovalDecision::Deny,
        )
        .await;
    assert_eq!(asked, None);
    result.unwrap();
    assert!(!f.fake.names().contains(&"try-index".to_owned()));
    // scratch still points at the deleted branch: there is nothing to
    // branch from.
    let e = f
        .run(
            agent(),
            "branch.create",
            json!({ "connection": "scratch", "name": "agent/migration" }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    // agent/* names need no question, and ids can't be names.
    f.run(
        agent(),
        "branch.create",
        json!({ "connection": "scratch", "name": "agent/migration", "parent": "main" }),
    )
    .await
    .unwrap();
    let e = f
        .run(
            user(),
            "branch.create",
            json!({ "connection": "scratch", "name": "br-main-1" }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidInput);
    let e = f
        .run(
            user(),
            "branch.create",
            json!({ "connection": "scratch", "name": "x", "at": "yesterday" }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidInput);
}

/// Against the real Neon API: lists the project's branches, creates
/// `agent/quarry-test-<pid>` and deletes it. Needs
/// `QUARRY_TEST_NEON_API_KEY` and `QUARRY_TEST_NEON_PROJECT`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a Neon account: QUARRY_TEST_NEON_API_KEY and QUARRY_TEST_NEON_PROJECT"]
async fn live_neon_branches() {
    let (Ok(key), Ok(project)) = (
        std::env::var("QUARRY_TEST_NEON_API_KEY"),
        std::env::var("QUARRY_TEST_NEON_PROJECT"),
    ) else {
        eprintln!("skipped: set QUARRY_TEST_NEON_API_KEY and QUARRY_TEST_NEON_PROJECT");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::init(dir.path(), Some("live")).unwrap();
    workspace
        .write_connection("neon", &neon_connection(&project, &[]))
        .unwrap();
    let secrets = Arc::new(MemorySecretStore::new());
    secrets
        .set(&workspace.neon_api_key("neon"), &Secret::new(key))
        .unwrap();
    let known = Arc::new(quarry_core::KnownWorkspaces::memory());
    known.add(&workspace).unwrap();
    let registry = quarry_core::build(quarry_core::Options {
        workspace: WorkspaceHandle::new(dir.path()),
        secrets,
        known,
        trust: common::trusted(&workspace),
        policy_file: None,
        audit: None,
        approvals: None,
    })
    .unwrap();
    let run = |action: &str, input: Value| {
        let registry = Arc::clone(&registry);
        let action = action.to_owned();
        async move {
            registry
                .invoke(Invocation::new(action, input, agent()))
                .await
        }
    };
    let list = run("branch.list", json!({ "connection": "neon" }))
        .await
        .unwrap();
    assert!(
        list["branches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["default"] == true)
    );
    let name = format!("agent/quarry-test-{}", std::process::id());
    let created = run(
        "branch.create",
        json!({ "connection": "neon", "name": name }),
    )
    .await
    .unwrap();
    let id = created["branch"]["id"].as_str().unwrap().to_owned();
    // Neon refuses changes while the branch is still being created.
    let mut deleted = None;
    for _ in 0..30 {
        match run(
            "branch.delete",
            json!({ "connection": "neon", "branch": id }),
        )
        .await
        {
            Ok(v) => {
                deleted = Some(v);
                break;
            }
            Err(_) => tokio::time::sleep(Duration::from_secs(2)).await,
        }
    }
    assert_eq!(deleted.unwrap()["branch"]["id"], id.as_str());
}
