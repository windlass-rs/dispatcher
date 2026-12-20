//! An in-process registry on a fake Kubernetes API, with a temp kubeconfig
//! and capstan.toml (never the user's).
//!
//! Contexts, all pointing at the same fake:
//! - `kind-dev`: not prod;
//! - `shop`: tagged prod in capstan.toml;
//! - `eks-production`: prod by its name.

#![allow(dead_code, clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use capstan_core::fake::FakeApi;
use capstan_core::{ApprovalBroker, Capstan, Clusters, ConfigStore, Options, Registry};
use serde_json::{Value, json};
use tempfile::TempDir;
use windlass_core::action::{ActionError, AuditRecord, AuditSink, Caller, ErrorCode, Invocation};

pub const DB_PASSWORD: &str = "hunter2";
/// base64 of [`DB_PASSWORD`].
pub const DB_PASSWORD_B64: &str = "aHVudGVyMg==";

#[derive(Default)]
pub struct Audit(pub Mutex<Vec<AuditRecord>>);

impl AuditSink for Audit {
    fn record(&self, record: &AuditRecord) {
        let mut r = record.clone();
        r.input = <Capstan as windlass_core::Product>::redact_input(&r.action, &r.input);
        self.0.lock().unwrap().push(r);
    }
}

pub struct Kube {
    pub fake: FakeApi,
    pub dir: TempDir,
    pub kubeconfig: PathBuf,
    pub config: PathBuf,
    pub audit: Arc<Audit>,
    pub broker: ApprovalBroker,
    pub registry: Arc<Registry>,
}

pub fn user() -> Caller {
    Caller::Cli {
        client: "test".into(),
    }
}

pub fn mcp() -> Caller {
    Caller::Mcp {
        client: "test-client".into(),
    }
}

pub fn agent_cli() -> Caller {
    Caller::AgentCli {
        harness: "claude-code".into(),
    }
}

pub const CONTEXTS: &[(&str, &str)] = &[
    ("kind-dev", "dev-user"),
    ("shop", "shop-user"),
    ("eks-production", "ops"),
];

impl Kube {
    pub fn new() -> Self {
        Self::with_policy(None)
    }

    /// With the user's rules `policy` (a `policy.toml`'s text).
    pub fn with_policy(policy: Option<&str>) -> Self {
        Self::build(policy, ApprovalBroker::no_responder())
    }

    /// With a broker the test answers ([`Kube::pending`]).
    pub fn interactive() -> Self {
        Self::build(None, ApprovalBroker::interactive())
    }

    fn build(policy: Option<&str>, broker: ApprovalBroker) -> Self {
        let fake = FakeApi::start();
        let dir = tempfile::tempdir().unwrap();
        let kubeconfig = dir.path().join("kubeconfig");
        std::fs::write(&kubeconfig, fake.kubeconfig(CONTEXTS)).unwrap();
        let config = dir.path().join("capstan.toml");
        std::fs::write(
            &config,
            format!(
                "# the test's\nprotected_namespaces = [\"payments\"]\n\n[contexts.shop]\nserver = \"{}\"\nuser = \"shop-user\"\ntags = [\"prod\"]\n",
                fake.url()
            ),
        )
        .unwrap();
        let audit = Arc::new(Audit::default());
        let policy_file = policy.map(|text| {
            let path = dir.path().join("policy.toml");
            std::fs::write(&path, text).unwrap();
            path
        });
        let registry = capstan_core::registry(Options {
            clusters: Arc::new(Clusters::at(vec![kubeconfig.clone()])),
            config: ConfigStore::new(Some(config.clone())),
            policy_file,
            audit: Some(Arc::clone(&audit) as Arc<dyn AuditSink>),
            broker: broker.clone(),
        })
        .unwrap();
        let kube = Self {
            fake,
            dir,
            kubeconfig,
            config,
            audit,
            broker,
            registry,
        };
        kube.seed();
        kube
    }

    /// The objects every test starts with.
    pub fn seed(&self) {
        self.fake.clear();
        for ns in ["default", "kube-system", "payments"] {
            self.fake.put(json!({ "apiVersion": "v1", "kind": "Namespace", "metadata": { "name": ns }, "status": { "phase": "Active" } }));
        }
        let template = |image: &str| {
            json!({
                "metadata": { "labels": { "app": "api" } },
                "spec": { "containers": [{
                    "name": "api", "image": image,
                    "env": [
                        { "name": "DB_PASSWORD", "value": DB_PASSWORD },
                        { "name": "LOG_LEVEL", "value": "info" },
                        { "name": "API_TOKEN", "valueFrom": { "secretKeyRef": { "name": "db", "key": "token" } } },
                    ],
                    "envFrom": [{ "secretRef": { "name": "db" } }],
                }]},
            })
        };
        self.fake.put(json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": { "name": "api", "namespace": "default", "uid": "deploy-uid",
                "annotations": { "deployment.kubernetes.io/revision": "2" } },
            "spec": { "replicas": 3, "selector": { "matchLabels": { "app": "api" } }, "template": template("api:1.1") },
            "status": { "replicas": 3, "readyReplicas": 3, "updatedReplicas": 3, "availableReplicas": 3 },
        }));
        for (rev, image) in [(1, "api:1.0"), (2, "api:1.1")] {
            let mut t = template(image);
            t["metadata"]["labels"]["pod-template-hash"] = json!(format!("h{rev}"));
            self.fake.put(json!({
                "apiVersion": "apps/v1", "kind": "ReplicaSet",
                "metadata": { "name": format!("api-{rev}"), "namespace": "default",
                    "labels": { "app": "api" },
                    "annotations": { "deployment.kubernetes.io/revision": rev.to_string() },
                    "ownerReferences": [{ "kind": "Deployment", "name": "api", "uid": "deploy-uid" }] },
                "spec": { "replicas": if rev == 2 { 3 } else { 0 }, "template": t },
            }));
        }
        for pod in ["api-2-a", "api-2-b"] {
            self.fake.put(json!({
                "apiVersion": "v1", "kind": "Pod",
                "metadata": { "name": pod, "namespace": "default", "labels": { "app": "api" } },
                "spec": { "containers": [{ "name": "api", "image": "api:1.1" }], "nodeName": "node-1" },
                "status": { "phase": "Running", "containerStatuses": [{ "ready": true, "restartCount": 0 }] },
            }));
            self.fake.set_logs(
                "default",
                pod,
                &format!("{pod} starting\n{pod} GET /health 200\n{pod} ERROR db timeout\n"),
                Some(&format!("{pod} panicked\n")),
            );
        }
        self.fake.put(json!({
            "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
            "metadata": { "name": "db", "namespace": "default", "annotations": {
                "kubectl.kubernetes.io/last-applied-configuration":
                    format!("{{\"data\":{{\"password\":\"{DB_PASSWORD_B64}\"}}}}") } },
            "data": { "password": DB_PASSWORD_B64, "token": "c2VjcmV0LXRva2Vu" },
        }));
        self.fake.put(json!({
            "apiVersion": "v1", "kind": "ConfigMap",
            "metadata": { "name": "cfg", "namespace": "default" },
            "data": { "mode": "fast" },
        }));
        self.fake.put(json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": { "name": "coredns", "namespace": "kube-system", "uid": "coredns-uid" },
            "spec": { "replicas": 2, "selector": { "matchLabels": { "k8s-app": "kube-dns" } },
                "template": { "metadata": { "labels": { "k8s-app": "kube-dns" } }, "spec": { "containers": [{ "name": "coredns", "image": "coredns:1.11" }] } } },
        }));
        self.fake.put(json!({
            "apiVersion": "v1", "kind": "Event",
            "metadata": { "name": "api.1", "namespace": "default", "creationTimestamp": "2026-01-01T00:00:00Z" },
            "type": "Normal", "reason": "ScalingReplicaSet",
            "involvedObject": { "kind": "Deployment", "name": "api", "namespace": "default" },
            "message": "Scaled up replica set api-2 to 3",
            "lastTimestamp": "2026-01-01T00:00:00Z",
        }));
    }

    pub async fn call(
        &self,
        caller: Caller,
        action: &str,
        input: Value,
    ) -> Result<Value, ActionError> {
        self.registry
            .invoke(Invocation::new(action, input, caller))
            .await
    }

    pub async fn ok(&self, action: &str, input: Value) -> Value {
        match self.call(user(), action, input).await {
            Ok(v) => v,
            Err(e) => panic!("{action}: {e:?}"),
        }
    }

    /// `allow`, `ask` (denied because nobody can answer here), `deny`, or
    /// `fail:<code>` when the policy let it run and it failed.
    pub async fn outcome(&self, caller: Caller, action: &str, input: Value) -> String {
        match self.call(caller, action, input).await {
            Ok(_) => "allow".into(),
            Err(e) if e.message == <Capstan as windlass_core::Product>::NO_RESPONDER_MESSAGE => {
                "ask".into()
            }
            Err(e) if e.code == ErrorCode::Denied => "deny".into(),
            Err(e) => format!("fail:{}", e.code),
        }
    }

    /// The first approval waiting for an answer (waits for one).
    pub async fn pending(&self) -> windlass_core::action::PendingApproval {
        loop {
            if let Some(p) = self.broker.pending().into_iter().next() {
                return p;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// Answers `pending` with "allow once".
    pub fn allow(&self, pending: &windlass_core::action::PendingApproval) {
        self.broker
            .respond(
                self.registry.events(),
                &pending.approval_id,
                windlass_core::action::ApprovalDecision::AllowOnce,
                None,
                &user(),
            )
            .unwrap();
    }

    /// Points `context` at `server` (a repointed kubeconfig entry).
    pub fn repoint(&self, context: &str, server: &str) {
        let text = std::fs::read_to_string(&self.kubeconfig).unwrap();
        let from = format!(
            "- name: {context}\n  cluster:\n    server: {}\n",
            self.fake.url()
        );
        let to = format!("- name: {context}\n  cluster:\n    server: {server}\n");
        assert!(text.contains(&from), "{text}");
        std::fs::write(&self.kubeconfig, text.replace(&from, &to)).unwrap();
    }
}

/// A Deployment manifest for `api` with `replicas`.
pub fn api_manifest(replicas: u32) -> String {
    format!(
        "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: api\nspec:\n  replicas: {replicas}\n"
    )
}
