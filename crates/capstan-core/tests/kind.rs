//! Capstan against a real cluster: the kubeconfig at
//! `$CAPSTAN_TEST_KUBECONFIG` (its current context), a kind cluster in CI
//! (the `capstan (kind)` job). Ignored by default; run it with
//!
//! ```sh
//! kind create cluster --name capstan-test --kubeconfig /tmp/kind.kubeconfig
//! CAPSTAN_TEST_KUBECONFIG=/tmp/kind.kubeconfig cargo test -p capstan-core --test kind -- --ignored
//! kind delete cluster --name capstan-test
//! ```
//!
//! Everything happens in a fresh namespace, deleted at the end.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use capstan_core::{ApprovalBroker, Clusters, ConfigStore, Options, Registry};
use futures::FutureExt;
use serde_json::{Value, json};
use windlass_core::action::{ActionError, Caller, Invocation};

struct Cluster {
    registry: Arc<Registry>,
    context: String,
    ns: String,
    _dir: tempfile::TempDir,
}

impl Cluster {
    async fn call(
        &self,
        caller: Caller,
        action: &str,
        mut input: Value,
    ) -> Result<Value, ActionError> {
        if action != "context.list" && action != "policy.test" {
            input["context"] = json!(self.context);
            if input.get("namespace").is_none() {
                input["namespace"] = json!(self.ns);
            }
        }
        self.registry
            .invoke(Invocation::new(action, input, caller))
            .await
    }

    async fn ok(&self, action: &str, input: Value) -> Value {
        match self.call(user(), action, input).await {
            Ok(v) => v,
            Err(e) => panic!("{action}: {e:?}"),
        }
    }

    /// Retries `action` until it succeeds and `done` holds (the cluster
    /// acts asynchronously), for up to 120 s.
    async fn eventually(&self, action: &str, input: Value, done: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let result = self.call(user(), action, input.clone()).await;
            match result {
                Ok(v) if done(&v) => return v,
                other => assert!(
                    Instant::now() < deadline,
                    "{action} never got there: {other:?}"
                ),
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

fn user() -> Caller {
    Caller::Cli {
        client: "kind-test".into(),
    }
}

fn mcp() -> Caller {
    Caller::Mcp {
        client: "kind-test".into(),
    }
}

fn manifest(ns: &str, replicas: u32, image: &str) -> String {
    format!(
        "apiVersion: v1\nkind: Namespace\nmetadata:\n  name: {ns}\n---\napiVersion: v1\nkind: Secret\nmetadata:\n  name: db\n  namespace: {ns}\nstringData:\n  password: hunter2\n---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: cfg\n  namespace: {ns}\ndata:\n  mode: fast\n---\napiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: pause\n  namespace: {ns}\nspec:\n  replicas: {replicas}\n  selector:\n    matchLabels:\n      app: pause\n  template:\n    metadata:\n      labels:\n        app: pause\n    spec:\n      containers:\n      - name: pause\n        image: {image}\n        env:\n        - name: DB_PASSWORD\n          valueFrom:\n            secretKeyRef:\n              name: db\n              key: password\n"
    )
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a cluster: set CAPSTAN_TEST_KUBECONFIG"]
async fn against_a_real_cluster() {
    let Some(path) = std::env::var_os("CAPSTAN_TEST_KUBECONFIG") else {
        eprintln!("CAPSTAN_TEST_KUBECONFIG is not set: skipped");
        return;
    };
    let clusters = Arc::new(Clusters::at(vec![path.into()]));
    let context = clusters.contexts().unwrap().current.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let registry = capstan_core::registry(Options {
        clusters,
        config: ConfigStore::new(Some(dir.path().join("capstan.toml"))),
        policy_file: None,
        audit: None,
        broker: ApprovalBroker::no_responder(),
    })
    .unwrap();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let c = Cluster {
        registry,
        context,
        ns: format!("capstan-test-{stamp}"),
        _dir: dir,
    };
    let result = std::panic::AssertUnwindSafe(run(&c)).catch_unwind().await;
    // Clean up whatever happened.
    let _ = c
        .call(
            user(),
            "resource.delete",
            json!({ "kind": "namespace", "name": c.ns, "namespace": "default" }),
        )
        .await;
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

async fn run(c: &Cluster) {
    let out = c.ok("context.list", json!({ "check": true })).await;
    let row = out["contexts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == c.context.as_str())
        .unwrap()
        .clone();
    assert_eq!(row["reachable"], true, "{row}");
    assert_eq!(row["prod"], false, "{row}");

    // A dry run creates nothing and diffs everything.
    let m = manifest(&c.ns, 1, "registry.k8s.io/pause:3.10");
    let out = c
        .ok("resource.apply", json!({ "manifest": m, "dry_run": true }))
        .await;
    let ops: Vec<&str> = out["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["operation"].as_str().unwrap())
        .collect();
    assert_eq!(ops, ["create"; 4], "{out}");
    assert!(
        !out.to_string().contains("hunter2") && !out.to_string().contains("aHVudGVyMg"),
        "{out}"
    );
    let err = c
        .call(
            user(),
            "resource.get",
            json!({ "kind": "ns", "name": c.ns }),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, windlass_core::action::ErrorCode::NotFound);

    // Apply it for real.
    let out = c.ok("resource.apply", json!({ "manifest": m })).await;
    assert!(
        out["summary"].as_str().unwrap().starts_with("create "),
        "{out}"
    );
    let again = c.ok("resource.diff", json!({ "manifest": m })).await;
    assert!(
        again["summary"].as_str().unwrap().contains("no change"),
        "{again}"
    );

    // Secrets: masked for everyone, revealed to the user.
    for caller in [user(), mcp()] {
        let out = c
            .call(
                caller,
                "resource.get",
                json!({ "kind": "secret", "name": "db" }),
            )
            .await
            .unwrap();
        let text = out.to_string();
        assert!(
            !text.contains("hunter2") && !text.contains("aHVudGVyMg"),
            "{text}"
        );
        assert!(text.contains("password: ••••"), "{text}");
    }
    let out = c.ok("resource.reveal", json!({ "name": "db" })).await;
    assert_eq!(out["data"]["password"], "hunter2");
    assert!(
        c.call(mcp(), "resource.reveal", json!({ "name": "db" }))
            .await
            .is_err()
    );

    // Lists, scale, restart, events.
    let out = c.ok("resource.list", json!({ "kind": "deploy" })).await;
    assert_eq!(out["rows"][0][0], "pause", "{out}");
    let out = c
        .ok(
            "workload.scale",
            json!({ "kind": "deployment", "name": "pause", "replicas": 2 }),
        )
        .await;
    assert_eq!(
        (out["from"].as_i64(), out["to"].as_i64()),
        (Some(1), Some(2))
    );
    c.ok(
        "workload.restart",
        json!({ "kind": "deployment", "name": "pause" }),
    )
    .await;
    c.ok("event.list", json!({})).await;

    // The restart made revision 2: roll back to 1.
    c.eventually(
        "resource.list",
        json!({ "kind": "replicasets", "selector": "app=pause" }),
        |v| v["rows"].as_array().is_some_and(|r| r.len() >= 2),
    )
    .await;
    let out = c
        .eventually("rollout.undo", json!({ "name": "pause" }), |_| true)
        .await;
    assert!(out["summary"].as_str().unwrap().contains("→"), "{out}");

    // Logs: pause writes none, but the call works once a pod runs.
    c.eventually(
        "log.read",
        json!({ "name": "deployment/pause", "tail": 10 }),
        |v| v["pods"].as_array().is_some_and(|p| !p.is_empty()),
    )
    .await;

    // The policy, on a real cluster: protected namespaces and prod.
    let err = c
        .call(
            mcp(),
            "resource.apply",
            json!({ "namespace": "kube-system",
            "manifest": "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: capstan-test\n" }),
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("protected"), "{err:?}");
    c.ok(
        "context.tag",
        json!({ "context": c.context, "tags": ["prod"] }),
    )
    .await;
    let err = c
        .call(
            mcp(),
            "resource.delete",
            json!({ "kind": "cm", "name": "cfg" }),
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("prod"), "{err:?}");
    let out = c
        .ok("resource.get", json!({ "kind": "cm", "name": "cfg" }))
        .await;
    assert!(out["yaml"].as_str().unwrap().contains("mode: fast"));

    // The user deletes.
    let out = c
        .ok("resource.delete", json!({ "kind": "cm", "name": "cfg" }))
        .await;
    assert_eq!(out["deleted"], json!(["cfg"]));
}
