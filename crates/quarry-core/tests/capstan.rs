//! Connections through a Capstan port forward (`via`; quarry-core's
//! `capstan` module): Quarry's registry calling Capstan's over the app mesh,
//! Capstan served from this process on its socket, both advertised in a
//! temp mesh directory with this process as each app's daemon.
//!
//! - `through_the_fake_api`: capstan-core's fake Kubernetes API, whose
//!   forward to the Postgres pod reaches a real Postgres when
//!   `QUARRY_TEST_POSTGRES_URL` is set (the `quarry (databases)` job), else
//!   a listener that counts connections (the forward is used; the driver
//!   then fails).
//! - `on_a_real_cluster` (ignored): Postgres deployed in a real cluster,
//!   the current context of `$CAPSTAN_TEST_KUBECONFIG` (kind, in the
//!   `capstan (kind)` job), queried through Capstan's real port forward:
//!
//!   ```sh
//!   kind create cluster --name capstan-test --kubeconfig /tmp/kind.kubeconfig
//!   CAPSTAN_TEST_KUBECONFIG=/tmp/kind.kubeconfig cargo test -p quarry-core --test capstan -- --ignored
//!   kind delete cluster --name capstan-test
//!   ```

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use capstan_core::{ApprovalBroker, CAPSTAN, Clusters, ConfigStore};
use quarry_core::capstan::CapstanMesh;
use quarry_core::{
    ConnectionTrust, KnownWorkspaces, Options, Registry, Workspace, WorkspaceHandle,
};
use serde_json::{Value, json};
use windlass_core::action::{ActionError, Caller, CancellationToken, ErrorCode, Invocation};
use windlass_core::secrets::{MemorySecretStore, SecretStore};
use windlass_protocol::mesh::{self, AppEntry, Link};
use windlass_protocol::{AppIdentity, Backend, RegistryBackend, ServerConfig, serve_with_config};

const QUARRY: AppIdentity = AppIdentity::new("quarry", "Quarry", "QUARRY", "0.0.1");

/// Quarry may open forwards on non-prod contexts without asking.
const TRUST_QUARRY: &str = r#"
[[rule]]
caller = "mcp:app:quarry"
action = "port.forward"
prod = false
decision = "allow"
"#;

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

/// Capstan's daemon, served from this process.
struct Capstan {
    registry: Arc<capstan_core::Registry>,
    shutdown: CancellationToken,
    entry: Option<mesh::Registration>,
}

impl Capstan {
    fn start(dir: &Path, apps: &Path, kubeconfig: PathBuf, policy: &str) -> Self {
        let config = dir.join("capstan.toml");
        std::fs::write(&config, "# the test's\n").unwrap();
        let policy_file = dir.join("capstan-policy.toml");
        std::fs::write(&policy_file, policy).unwrap();
        let registry = capstan_core::registry(capstan_core::Options {
            clusters: Arc::new(Clusters::at(vec![kubeconfig])),
            config: ConfigStore::new(Some(config)),
            policy_file: Some(policy_file),
            audit: None,
            broker: ApprovalBroker::no_responder(),
        })
        .unwrap();
        let socket = dir.join("capstan.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let backend: Arc<dyn Backend<Event = windlass_core::events::Event>> =
            Arc::new(RegistryBackend::tokio(Arc::clone(&registry)));
        let shutdown = CancellationToken::new();
        tokio::spawn(serve_with_config(
            listener,
            backend,
            shutdown.clone(),
            ServerConfig {
                mesh_dir: Some(apps.to_owned()),
                ..ServerConfig::new(&CAPSTAN)
            },
        ));
        let entry = mesh::register_in(apps, &AppEntry::new(&CAPSTAN, &socket)).unwrap();
        Self {
            registry,
            shutdown,
            entry: Some(entry),
        }
    }

    async fn call(&self, action: &str, input: Value) -> Value {
        self.registry
            .invoke(Invocation::new(action, input, user()))
            .await
            .unwrap()
    }

    async fn stop(&mut self) {
        let _ = self.call("port.stop", json!({ "all": true })).await;
        self.entry = None;
        self.shutdown.cancel();
    }
}

/// Quarry's registry, its workspace and its link to Capstan.
struct Quarry {
    dir: tempfile::TempDir,
    apps: PathBuf,
    registry: Arc<Registry>,
    store: Arc<MemorySecretStore>,
    _socket: std::os::unix::net::UnixListener,
    _entry: mesh::Registration,
}

impl Quarry {
    /// A workspace whose connections are `connections` (name, file text).
    fn new(connections: &[(&str, String)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("windlass/apps");
        let workspace = Workspace::init(&dir.path().join("ws"), None).unwrap();
        for (name, text) in connections {
            std::fs::write(
                workspace.root().join(format!("connections/{name}.toml")),
                text,
            )
            .unwrap();
        }
        // This process is Quarry's daemon on the mesh (a live socket, or
        // discovery would drop the entry).
        let socket_path = dir.path().join("quarry.sock");
        let socket = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
        let entry = mesh::register_in(&apps, &AppEntry::new(&QUARRY, &socket_path)).unwrap();
        let capstan = CapstanMesh::new(Link::new("capstan", &QUARRY).in_dir(&apps));
        let trust = ConnectionTrust::memory().with_capstan(Arc::new(capstan));
        let known = Arc::new(KnownWorkspaces::memory());
        known.add(&workspace).unwrap();
        let store = Arc::new(MemorySecretStore::new());
        let registry = quarry_core::build(Options {
            workspace: WorkspaceHandle::new(workspace.root()),
            secrets: store.clone(),
            known,
            trust: Arc::new(trust),
            policy_file: None,
            audit: None,
            approvals: None,
        })
        .unwrap();
        Self {
            dir,
            apps,
            registry,
            store,
            _socket: socket,
            _entry: entry,
        }
    }

    fn workspace(&self) -> Workspace {
        Workspace::open(&self.dir.path().join("ws")).unwrap()
    }

    async fn call(&self, caller: Caller, action: &str, input: Value) -> Result<Value, ActionError> {
        self.registry
            .invoke(Invocation::new(action, input, caller))
            .await
    }
}

fn via(name: &str, context: &str, namespace: &str, user: &str, database: &str) -> String {
    format!(
        "engine = \"postgres\"\ndatabase = \"{database}\"\nuser = \"{user}\"\nsslmode = \"disable\"\n\
         via = {{ capstan = \"svc/{name}\", context = \"{context}\", namespace = \"{namespace}\", port = 5432 }}\n"
    )
}

/// Where the forward's connections go: a real Postgres
/// (`QUARRY_TEST_POSTGRES_URL`), with its user, database and password, or
/// a listener that counts the connections it gets.
struct DbBackend {
    address: std::net::SocketAddr,
    real: Option<(String, String, Option<String>)>,
    accepted: Arc<AtomicUsize>,
}

async fn backend() -> DbBackend {
    let accepted = Arc::new(AtomicUsize::new(0));
    if let Ok(raw) = std::env::var("QUARRY_TEST_POSTGRES_URL") {
        let url = url::Url::parse(&raw).unwrap();
        let host = url.host_str().unwrap();
        let host = if host == "localhost" {
            "127.0.0.1"
        } else {
            host
        };
        let address = format!("{host}:{}", url.port().unwrap_or(5432))
            .parse()
            .unwrap();
        let database = url.path().trim_start_matches('/').to_owned();
        return DbBackend {
            address,
            real: Some((
                url.username().to_owned(),
                database,
                url.password().map(str::to_owned),
            )),
            accepted,
        };
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let count = Arc::clone(&accepted);
    tokio::spawn(async move {
        while let Ok((conn, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            drop(conn);
        }
    });
    DbBackend {
        address,
        real: None,
        accepted,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn through_the_fake_api() {
    let db = backend().await;
    let (user_name, database) = db
        .real
        .as_ref()
        .map_or(("app".to_owned(), "app".to_owned()), |(u, d, _)| {
            (u.clone(), d.clone())
        });
    let quarry = Quarry::new(&[
        (
            "pg",
            via("postgres", "kind-dev", "shop", &user_name, &database),
        ),
        (
            "pgprod",
            via("postgres", "eks-production", "shop", &user_name, &database),
        ),
    ]);
    if let Some((_, _, Some(password))) = &db.real {
        quarry
            .store
            .set(
                &quarry.workspace().password_key("pg"),
                &password.as_str().into(),
            )
            .unwrap();
    }

    // Capstan isn't running: the call says how to start it.
    let err = quarry
        .call(user(), "connection.test", json!({ "connection": "pg" }))
        .await
        .unwrap_err();
    assert!(
        err.message.contains("needs Capstan, which isn't running")
            && err.message.contains("capstan daemon start"),
        "{err:?}"
    );
    assert_eq!(
        err.details.as_ref().map(|d| &d["mesh"]),
        Some(&json!({ "app": "capstan", "state": "not_running" })),
        "{err:?}"
    );

    // The cluster: Service shop/postgres → pod postgres-1:5432, routed to
    // the backend. eks-production is prod (by its name).
    let fake = capstan_core::fake::FakeApi::start();
    fake.put(json!({ "apiVersion": "v1", "kind": "Namespace", "metadata": { "name": "shop" }, "status": { "phase": "Active" } }));
    fake.put(json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": { "name": "postgres-1", "namespace": "shop", "labels": { "app": "postgres" } },
        "spec": { "containers": [{ "name": "postgres", "image": "postgres:17",
            "ports": [{ "name": "pg", "containerPort": 5432 }] }] },
        "status": { "phase": "Running", "conditions": [{ "type": "Ready", "status": "True" }] },
    }));
    fake.put(json!({
        "apiVersion": "v1", "kind": "Service",
        "metadata": { "name": "postgres", "namespace": "shop" },
        "spec": { "selector": { "app": "postgres" }, "ports": [{ "port": 5432, "targetPort": "pg" }] },
    }));
    fake.route("postgres-1", 5432, db.address);
    let kubeconfig = quarry.dir.path().join("kubeconfig");
    std::fs::write(
        &kubeconfig,
        fake.kubeconfig(&[("kind-dev", "dev-user"), ("eks-production", "ops")]),
    )
    .unwrap();
    let mut capstan = Capstan::start(quarry.dir.path(), &quarry.apps, kubeconfig, TRUST_QUARRY);

    // Each connection is as prod as its Capstan context, and named by its
    // service.
    let list = quarry
        .call(user(), "connection.list", json!({}))
        .await
        .unwrap();
    let row = |name: &str| {
        list["connections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .cloned()
            .unwrap()
    };
    assert_eq!(
        row("pg")["via"],
        "capstan://kind-dev/shop/service/postgres:5432",
        "{list}"
    );
    assert_eq!(row("pg")["prod"], false, "{list}");
    assert_eq!(row("pgprod")["prod"], true, "{list}");
    assert_eq!(row("pg")["host"], Value::Null, "{list}");

    // An agent's read on the prod one asks (Quarry's own rule, from
    // Capstan's tag), before any forward is opened.
    let err = quarry
        .call(
            agent(),
            "query.run",
            json!({ "connection": "pgprod", "sql": "select 1" }),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ApprovalRequired, "{err:?}");
    assert_eq!(
        capstan.call("port.list", json!({})).await["forwards"],
        json!([])
    );

    // An agent's read on the dev one: allowed by Quarry, and the forward
    // by Capstan (its user's rule trusts Quarry on non-prod contexts).
    let out = quarry
        .call(
            agent(),
            "query.run",
            json!({ "connection": "pg", "sql": "select 1" }),
        )
        .await;
    match &db.real {
        Some(_) => {
            let out = out.unwrap();
            assert_eq!(out["result_sets"][0]["rows"], json!([[1]]), "{out}");
        }
        None => {
            // No Postgres: the driver reached the backend through the
            // forward, then failed.
            assert!(out.is_err(), "{out:?}");
            assert!(db.accepted.load(Ordering::SeqCst) >= 1);
        }
    }
    let list = capstan.call("port.list", json!({})).await;
    let forwards = list["forwards"].as_array().unwrap();
    assert_eq!(forwards.len(), 1, "{list}");
    assert_eq!(forwards[0]["target"], "service/postgres", "{list}");
    assert_eq!(
        forwards[0]["started_by"], "MCP client \"app:quarry\"",
        "{list}"
    );

    // The user's own call on the prod one: no forward runs, so Quarry asks
    // Capstan for one, which asks its user (on a prod context, every
    // time). Nobody answers here: Capstan refuses, and the error says it
    // was Capstan, so the app can word it and offer a retry.
    let err = quarry
        .call(user(), "connection.test", json!({ "connection": "pgprod" }))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Denied, "{err:?}");
    let details = err.details.clone().unwrap_or_default();
    assert_eq!(
        details["mesh"],
        json!({ "app": "capstan", "state": "denied" }),
        "{err:?}"
    );
    assert_eq!(details["action"], "port.forward", "{err:?}");
    capstan.stop().await;
}

/// The cluster the test runs on, or `None` to skip.
fn real_kubeconfig() -> Option<PathBuf> {
    std::env::var_os("CAPSTAN_TEST_KUBECONFIG").map(PathBuf::from)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a real cluster: CAPSTAN_TEST_KUBECONFIG (the `capstan (kind)` job)"]
async fn on_a_real_cluster() {
    let Some(kubeconfig) = real_kubeconfig() else {
        eprintln!("skipping: CAPSTAN_TEST_KUBECONFIG is not set");
        return;
    };
    let ns = format!("quarry-mesh-{}", std::process::id());
    let quarry = Quarry::new(&[]);
    let mut capstan = Capstan::start(quarry.dir.path(), &quarry.apps, kubeconfig, TRUST_QUARRY);
    let contexts = capstan.call("context.list", json!({})).await;
    let context = contexts["current"].as_str().unwrap().to_owned();
    let on = |mut input: Value| {
        input["context"] = json!(context);
        input
    };
    // Postgres in a namespace of its own.
    let manifest = format!(
        r#"apiVersion: v1
kind: Namespace
metadata:
  name: {ns}
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: postgres
  namespace: {ns}
spec:
  replicas: 1
  selector:
    matchLabels: {{ app: postgres }}
  template:
    metadata:
      labels: {{ app: postgres }}
    spec:
      containers:
        - name: postgres
          image: postgres:17-alpine
          env:
            - {{ name: POSTGRES_PASSWORD, value: quarry }}
          ports:
            - {{ name: pg, containerPort: 5432 }}
          readinessProbe:
            exec: {{ command: ["pg_isready", "-U", "postgres"] }}
            periodSeconds: 2
---
apiVersion: v1
kind: Service
metadata:
  name: postgres
  namespace: {ns}
spec:
  selector: {{ app: postgres }}
  ports:
    - {{ port: 5432, targetPort: pg }}
"#
    );
    capstan
        .call("resource.apply", on(json!({ "manifest": manifest })))
        .await;
    std::fs::write(
        quarry.workspace().root().join("connections/pg.toml"),
        via("postgres", &context, &ns, "postgres", "postgres"),
    )
    .unwrap();
    quarry
        .store
        .set(&quarry.workspace().password_key("pg"), &"quarry".into())
        .unwrap();
    // Wait for the pod, then query through a real forward.
    let deadline = Instant::now() + Duration::from_secs(240);
    let out = loop {
        let out = quarry
            .call(
                user(),
                "query.run",
                json!({ "connection": "pg", "sql": "select 1 as one" }),
            )
            .await;
        match out {
            Ok(out) => break out,
            Err(e) => {
                assert!(Instant::now() < deadline, "Postgres never answered: {e:?}");
                // A forward to a pod that wasn't ready ends; ask again.
                let _ = capstan.call("port.stop", json!({ "all": true })).await;
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
    };
    assert_eq!(out["result_sets"][0]["rows"], json!([[1]]), "{out}");
    let list = quarry
        .call(user(), "connection.list", json!({}))
        .await
        .unwrap();
    assert_eq!(list["connections"][0]["prod"], false, "{list}");
    let _ = capstan
        .registry
        .invoke(Invocation::new(
            "resource.delete",
            on(json!({ "kind": "namespace", "name": ns })),
            user(),
        ))
        .await;
    capstan.stop().await;
}
