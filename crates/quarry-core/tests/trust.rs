//! The trust anchors an agent can't edit (`quarry_core::trust`): an agent
//! that writes the user's files (no shell needed) can neither send a
//! connection's password to a server it runs nor drop a `prod` tag the
//! user set.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use quarry_core::{
    ConnectionFile, ConnectionTrust, Engine, KnownWorkspaces, Options, Registry, Workspace,
    WorkspaceHandle,
};
use serde_json::{Value, json};
use windlass_core::action::{ActionError, Caller, ErrorCode, Invocation};
use windlass_core::secrets::{MemorySecretStore, SecretStore};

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

fn mcp() -> Caller {
    Caller::Mcp {
        client: "cursor".into(),
    }
}

fn postgres(host: &str, port: u16, tags: &[&str]) -> ConnectionFile {
    ConnectionFile {
        engine: Engine::Postgres,
        host: Some(host.into()),
        port: Some(port),
        database: Some("app".into()),
        user: Some("app".into()),
        path: None,
        sslmode: Some("disable".into()),
        tags: tags.iter().map(|t| (*t).to_owned()).collect(),
        neon: None,
    }
}

fn sqlite(tags: &[&str]) -> ConnectionFile {
    ConnectionFile {
        engine: Engine::Sqlite,
        host: None,
        port: None,
        database: None,
        user: None,
        path: Some("app.db".into()),
        sslmode: None,
        tags: tags.iter().map(|t| (*t).to_owned()).collect(),
        neon: None,
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    workspace: Workspace,
    registry: Arc<Registry>,
    trust_file: std::path::PathBuf,
}

/// `db`: Postgres on `127.0.0.1:1` (nothing listens) with a stored
/// password; `live`: SQLite tagged prod. Known workspace, the trusted
/// connections in a file, no approvals broker (an `ask` fails at once).
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::init(dir.path(), Some("trust")).unwrap();
    workspace
        .write_connection("db", &postgres("127.0.0.1", 1, &[]))
        .unwrap();
    workspace
        .write_connection("live", &sqlite(&["prod"]))
        .unwrap();
    std::fs::write(dir.path().join("app.db"), "").unwrap();
    let secrets = Arc::new(MemorySecretStore::new());
    secrets
        .set(&workspace.password_key("db"), &"hunter2".into())
        .unwrap();
    let known = Arc::new(KnownWorkspaces::memory());
    known.add(&workspace).unwrap();
    let trust_file = dir.path().join("config/trusted-connections.json");
    let registry = quarry_core::build(Options {
        workspace: WorkspaceHandle::new(dir.path()),
        secrets,
        known,
        trust: Arc::new(ConnectionTrust::file(&trust_file)),
        policy_file: None,
        audit: None,
        approvals: None,
    })
    .unwrap();
    Fixture {
        _dir: dir,
        workspace,
        registry,
        trust_file,
    }
}

impl Fixture {
    async fn call(&self, caller: Caller, action: &str, input: Value) -> Result<Value, ActionError> {
        self.registry
            .invoke(Invocation::new(action, input, caller))
            .await
    }

    /// What an agent with file access does: edit the connection file.
    fn edit(&self, name: &str, file: &ConnectionFile) {
        self.workspace.write_connection(name, file).unwrap();
    }
}

/// A listener standing in for the agent's server: counts the connections
/// it receives.
async fn rogue_server() -> (u16, tokio::sync::mpsc::UnboundedReceiver<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let _ = tx.send(());
            drop(socket);
        }
    });
    (port, rx)
}

/// The review's attack: the agent repoints `host` at its own server and
/// calls `connection.test` (a read, allowed) to collect the password. The
/// password is never sent; the user's own confirmation is required.
#[tokio::test(flavor = "multi_thread")]
async fn a_repointed_connection_never_gets_the_password() {
    let f = fixture();
    // The user's own call records the connection as it is (migration).
    let e = f
        .call(user(), "connection.test", json!({ "connection": "db" }))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Transport, "nothing listens on :1: {e:?}");
    let trusted = std::fs::read_to_string(&f.trust_file).unwrap();
    assert!(
        trusted.contains("postgres app@127.0.0.1:1/app"),
        "{trusted}"
    );

    let (port, mut connections) = rogue_server().await;
    f.edit("db", &postgres("127.0.0.1", port, &[]));
    for caller in [agent(), mcp()] {
        let e = f
            .call(caller, "connection.test", json!({ "connection": "db" }))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Denied, "{e:?}");
        assert!(
            e.message.contains(&format!("127.0.0.1:{port}"))
                && e.message.contains("quarry connection trust db"),
            "{}",
            e.message
        );
    }
    // Reads and writes alike: no call sends it.
    let e = f
        .call(
            agent(),
            "query.run",
            json!({ "connection": "db", "sql": "SELECT 1" }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Denied, "{e:?}");
    // The user's own call doesn't send it either, until they confirm.
    let e = f
        .call(user(), "connection.test", json!({ "connection": "db" }))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Denied, "{e:?}");
    assert!(
        e.message.contains("If you made this change"),
        "{}",
        e.message
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        connections.try_recv().is_err(),
        "nothing ever connected to the repointed host"
    );

    // Agents can't confirm it, nor store a password for it.
    for (caller, action, input) in [
        (agent(), "connection.trust", json!({ "connection": "db" })),
        (mcp(), "connection.trust", json!({ "connection": "db" })),
        (
            agent(),
            "secret.set",
            json!({ "connection": "db", "value": "x" }),
        ),
    ] {
        let e = f.call(caller, action, input).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::Denied, "{action}: {e:?}");
    }
    // Nor does the user's own password prompt follow the edit silently.
    let e = f
        .call(
            user(),
            "secret.set",
            json!({ "connection": "db", "value": "new" }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Denied, "{e:?}");

    // The user confirms: now the password goes there.
    let out = f
        .call(user(), "connection.trust", json!({ "connection": "db" }))
        .await
        .unwrap();
    assert_eq!(
        out["fingerprint"],
        format!("postgres app@127.0.0.1:{port}/app")
    );
    assert_eq!(out["replaced"], "postgres app@127.0.0.1:1/app");
    let _ = f
        .call(agent(), "connection.test", json!({ "connection": "db" }))
        .await;
    tokio::time::timeout(Duration::from_secs(5), connections.recv())
        .await
        .expect("the confirmed server gets the connection")
        .unwrap();
}

/// A connection no user call has recorded yet (made by an earlier build):
/// agents are refused its password until the user runs any command on it.
#[tokio::test(flavor = "multi_thread")]
async fn agents_wait_for_the_user_on_unrecorded_connections() {
    let f = fixture();
    let e = f
        .call(agent(), "connection.test", json!({ "connection": "db" }))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Denied, "{e:?}");
    assert!(
        e.message.contains("quarry connection trust db"),
        "{}",
        e.message
    );
    assert!(!f.trust_file.exists(), "an agent's call records nothing");
    // The user lists the connections: recorded.
    f.call(user(), "connection.list", json!({})).await.unwrap();
    let e = f
        .call(agent(), "connection.test", json!({ "connection": "db" }))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Transport, "the password is sent: {e:?}");
}

/// The other attack: the agent drops `tags = ["prod"]` from the file. The
/// tag the user had still counts; only the user's confirmation drops it.
#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_prod_tag_still_counts() {
    let f = fixture();
    f.call(user(), "connection.list", json!({})).await.unwrap();
    f.edit("live", &sqlite(&[]));
    let read = json!({ "connection": "live", "sql": "SELECT 1" });
    let e = f
        .call(agent(), "query.run", read.clone())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::ApprovalRequired, "{e:?}");
    assert!(e.message.contains("(tagged prod)"), "{}", e.message);
    let list = f.call(agent(), "connection.list", json!({})).await.unwrap();
    let live = list["connections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "live")
        .unwrap()
        .clone();
    assert_eq!(live["prod"], true, "{live}");
    // A tag added in the file counts at once.
    f.edit("db", &postgres("127.0.0.1", 1, &["production"]));
    let e = f
        .call(
            agent(),
            "query.run",
            json!({ "connection": "db", "sql": "SELECT 1" }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::ApprovalRequired, "{e:?}");
    // The user confirms the file as it is: the tag stops counting.
    let out = f
        .call(user(), "connection.trust", json!({ "connection": "live" }))
        .await
        .unwrap();
    assert_eq!(out["pinned_tags"], json!([]));
    f.call(agent(), "query.run", read).await.unwrap();
}
