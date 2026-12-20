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
    clusters: Arc<Clusters>,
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

/// nginx behind a Service, with the Secret's password in its environment.
fn nginx(ns: &str) -> String {
    format!(
        "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: web\n  namespace: {ns}\nspec:\n  replicas: 1\n  selector:\n    matchLabels:\n      app: web\n  template:\n    metadata:\n      labels:\n        app: web\n    spec:\n      containers:\n      - name: nginx\n        image: nginx:1.27-alpine\n        ports:\n        - name: http\n          containerPort: 80\n        env:\n        - name: DB_PASSWORD\n          valueFrom:\n            secretKeyRef:\n              name: db\n              key: password\n---\napiVersion: v1\nkind: Service\nmetadata:\n  name: web\n  namespace: {ns}\nspec:\n  selector:\n    app: web\n  ports:\n  - port: 8080\n    targetPort: http\n"
    )
}

/// An HTTP GET through a local address: the response's text.
async fn http_get(address: String) -> std::io::Result<String> {
    tokio::task::spawn_blocking(move || {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(&address)?;
        stream.set_read_timeout(Some(Duration::from_secs(20)))?;
        stream.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
        let mut text = String::new();
        stream.read_to_string(&mut text)?;
        Ok(text)
    })
    .await
    .unwrap()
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
        clusters: Arc::clone(&clusters),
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
        clusters,
        context,
        ns: format!("capstan-test-{stamp}"),
        _dir: dir,
    };
    let result = std::panic::AssertUnwindSafe(run(&c)).catch_unwind().await;
    // Clean up whatever happened.
    let _ = c.call(user(), "port.stop", json!({ "all": true })).await;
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

    taking_over(c).await;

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

    // Exec and a port forward, on nginx.
    c.ok("resource.apply", json!({ "manifest": nginx(&c.ns) }))
        .await;
    c.eventually(
        "pod.exec",
        json!({ "name": "deployment/web", "command": ["echo", "hello from capstan"] }),
        |v| v["exit_code"] == 0,
    )
    .await;
    let out = c
        .ok(
            "pod.exec",
            json!({ "name": "deployment/web", "command": ["sh", "-c", "env; echo oops >&2; exit 4"] }),
        )
        .await;
    let text = out.to_string();
    assert_eq!(out["exit_code"], 4, "{out}");
    assert_eq!(out["stderr"], "oops\n", "{out}");
    assert!(
        !text.contains("hunter2") && out["stdout"].as_str().unwrap().contains("DB_PASSWORD=••••"),
        "{out}"
    );
    let out = c
        .ok(
            "pod.exec",
            json!({ "name": "deployment/web", "command": ["cat"], "stdin": "piped\n" }),
        )
        .await;
    assert_eq!(out["stdout"], "piped\n", "{out}");
    let out = c
        .ok(
            "pod.exec",
            json!({ "name": "deployment/web", "command": ["sleep", "30"], "timeout": "2s" }),
        )
        .await;
    assert_eq!(out["timed_out"], true, "{out}");
    let err = c
        .call(
            mcp(),
            "pod.exec",
            json!({ "name": "deployment/web", "command": ["ls"] }),
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("approval"), "{err:?}");

    let forward = c.ok("port.forward", json!({ "name": "svc/web" })).await;
    assert_eq!(
        (forward["port"].as_u64(), forward["pod_port"].as_u64()),
        (Some(8080), Some(80)),
        "{forward}"
    );
    let address = forward["address"].as_str().unwrap().to_owned();
    for _ in 0..2 {
        let page = http_get(address.clone()).await.unwrap();
        assert!(
            page.starts_with("HTTP/1.1 200 OK") && page.contains("Welcome to nginx"),
            "{page}"
        );
    }
    let list = c.ok("port.list", json!({})).await;
    assert_eq!(list["forwards"][0]["connections"], 2, "{list}");
    c.ok("port.stop", json!({ "id": forward["id"] })).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while http_get(address.clone()).await.is_ok() {
        assert!(
            Instant::now() < deadline,
            "the forward's port is still open"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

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
    let err = c
        .call(
            mcp(),
            "pod.exec",
            json!({ "name": "deployment/web", "command": ["ls"] }),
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

/// An object `kubectl create` made (its fields owned by that manager):
/// the dry run shows the real diff and the fields it takes over, and the
/// apply takes them over (the API server's own conflict, parsed).
async fn taking_over(c: &Cluster) {
    use kube::api::{Api, DynamicObject, PostParams};
    use kube::discovery::ApiResource;

    let client = c.clusters.client(&c.context).await.unwrap();
    let resource = ApiResource::erase::<k8s_openapi::api::core::v1::ConfigMap>(&());
    let api: Api<DynamicObject> = Api::namespaced_with(client, &c.ns, &resource);
    let object: DynamicObject = serde_json::from_value(json!({
        "apiVersion": "v1", "kind": "ConfigMap",
        "metadata": { "name": "web-config", "namespace": c.ns },
        "data": { "feature_x": "off", "mode": "fast" },
    }))
    .unwrap();
    let params = PostParams {
        field_manager: Some("kubectl-create".into()),
        ..PostParams::default()
    };
    api.create(&params, &object).await.unwrap();

    let m = format!(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: web-config\n  namespace: {}\ndata:\n  feature_x: \"on\"\n  mode: fast\n",
        c.ns
    );
    let out = c
        .ok("resource.apply", json!({ "manifest": m, "dry_run": true }))
        .await;
    let diff = out["diff"].as_str().unwrap();
    assert!(
        diff.contains("-  feature_x: \"off\"") && diff.contains("+  feature_x: \"on\""),
        "{out}"
    );
    assert_eq!(
        out["objects"][0]["takes_over"],
        json!([{ "manager": "kubectl-create", "fields": [".data.feature_x"] }]),
        "{out}"
    );
    assert!(
        out["summary"]
            .as_str()
            .unwrap()
            .contains("takes over .data.feature_x of configmap/web-config from kubectl-create"),
        "{out}"
    );
    let live = api.get("web-config").await.unwrap();
    assert_eq!(live.data["data"]["feature_x"], "off");

    let out = c.ok("resource.apply", json!({ "manifest": m })).await;
    assert_eq!(out["objects"][0]["operation"], "update", "{out}");
    let live = api.get("web-config").await.unwrap();
    assert_eq!(live.data["data"]["feature_x"], "on");
    let owner = live
        .metadata
        .managed_fields
        .unwrap_or_default()
        .into_iter()
        .find(|f| {
            f.fields_v1
                .as_ref()
                .is_some_and(|v| v.0.pointer("/f:data/f:feature_x").is_some())
        })
        .and_then(|f| f.manager);
    assert_eq!(owner.as_deref(), Some("capstan"));
    let again = c.ok("resource.diff", json!({ "manifest": m })).await;
    assert!(again["objects"][0].get("takes_over").is_none(), "{again}");
}
