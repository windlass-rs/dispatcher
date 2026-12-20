//! Capstan's actions against the fake Kubernetes API.

#![allow(clippy::unwrap_used)]

mod common;

use common::{DB_PASSWORD, DB_PASSWORD_B64, Kube, api_manifest, mcp, user};
use serde_json::{Value, json};

fn no_secret(v: &Value) {
    let text = v.to_string();
    for leak in [
        DB_PASSWORD,
        DB_PASSWORD_B64,
        "c2VjcmV0LXRva2Vu",
        "secret-token",
        "token-",
    ] {
        assert!(!text.contains(leak), "{leak} leaked: {text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn contexts_show_tags_and_prod_but_no_credentials() {
    let k = Kube::new();
    let out = k.ok("context.list", json!({})).await;
    no_secret(&out);
    let row = |name: &str| {
        out["contexts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(out["current"], "kind-dev");
    assert_eq!(row("kind-dev")["prod"], false);
    assert_eq!(row("shop")["prod"], true);
    assert_eq!(row("shop")["tags"], json!(["prod"]));
    assert_eq!(row("eks-production")["prod"], true);
    assert!(
        row("eks-production")["prod_reason"]
            .as_str()
            .unwrap()
            .contains("name")
    );
    let protected = row("kind-dev")["protected_namespaces"].clone();
    assert_eq!(
        protected,
        json!(["kube-node-lease", "kube-public", "kube-system", "payments"])
    );
    // Reachability: every context points at the fake.
    let out = k.ok("context.list", json!({ "check": true })).await;
    assert!(
        out["contexts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["reachable"] == true),
        "{out}"
    );
    assert_eq!(out["contexts"][0]["version"], "v1.33.0-fake");
    // Nothing in Debug either.
    let debug = format!("{:?}", k.registry);
    assert!(!debug.contains("token-"), "{debug}");
}

#[tokio::test(flavor = "multi_thread")]
async fn secret_values_never_leave_for_any_caller() {
    let k = Kube::new();
    for caller in [user(), mcp()] {
        let out = k
            .call(
                caller.clone(),
                "resource.get",
                json!({ "context": "kind-dev", "kind": "secret", "name": "db" }),
            )
            .await
            .unwrap();
        no_secret(&out);
        let yaml = out["yaml"].as_str().unwrap();
        assert!(yaml.contains("password: ••••"), "{yaml}");
        assert!(!yaml.contains("managedFields"), "{yaml}");

        let out = k
            .call(
                caller.clone(),
                "resource.get",
                json!({ "context": "kind-dev", "kind": "deploy", "name": "api", "format": "json" }),
            )
            .await
            .unwrap();
        no_secret(&out);
        let container = &out["object"]["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(
            container["env"][0],
            json!({ "name": "DB_PASSWORD", "value": "••••" })
        );
        assert_eq!(container["env"][1]["value"], "info");
        assert_eq!(
            container["env"][2]["valueFrom"]["secretKeyRef"]["name"],
            "db"
        );
        assert_eq!(container["envFrom"][0]["secretRef"]["name"], "db");

        let out = k
            .call(
                caller.clone(),
                "resource.list",
                json!({ "context": "kind-dev", "kind": "secrets" }),
            )
            .await
            .unwrap();
        no_secret(&out);
        assert_eq!(out["columns"], json!(["NAME", "TYPE", "DATA", "AGE"]));
        assert_eq!(
            out["rows"][0].as_array().unwrap()[..3],
            [json!("db"), json!("Opaque"), json!("2")]
        );
    }
    // Revealing is the user's alone.
    let out = k
        .ok(
            "resource.reveal",
            json!({ "context": "kind-dev", "name": "db" }),
        )
        .await;
    assert_eq!(out["data"]["password"], DB_PASSWORD);
    let err = k
        .call(
            mcp(),
            "resource.reveal",
            json!({ "context": "kind-dev", "name": "db" }),
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("shown to the user only"), "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_are_compact_tables() {
    let k = Kube::new();
    let out = k
        .ok(
            "resource.list",
            json!({ "context": "kind-dev", "kind": "deploy" }),
        )
        .await;
    assert_eq!(
        out["columns"],
        json!(["NAME", "READY", "UP-TO-DATE", "AVAILABLE", "AGE", "IMAGES"])
    );
    assert_eq!(
        out["rows"][0].as_array().unwrap()[..2],
        [json!("api"), json!("3/3")]
    );
    let out = k
        .ok("resource.list", json!({ "context": "kind-dev", "kind": "pods", "all_namespaces": true, "selector": "app=api" }))
        .await;
    assert_eq!(out["columns"][0], "NAMESPACE");
    assert_eq!(out["rows"].as_array().unwrap().len(), 2);
    let out = k
        .ok(
            "resource.list",
            json!({ "context": "kind-dev", "kind": "ns" }),
        )
        .await;
    assert!(out.get("namespace").is_none());
    assert_eq!(out["rows"].as_array().unwrap().len(), 3);
    let err = k
        .call(
            user(),
            "resource.list",
            json!({ "context": "kind-dev", "kind": "widgets" }),
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("unknown kind"), "{err:?}");
    let err = k
        .call(
            user(),
            "resource.list",
            json!({ "context": "nope", "kind": "pods" }),
        )
        .await
        .unwrap_err();
    assert!(
        err.message.contains("kind-dev, shop, eks-production"),
        "{err:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn apply_dry_runs_diff_and_applies() {
    let k = Kube::new();
    let out = k
        .ok(
            "resource.apply",
            json!({ "context": "kind-dev", "manifest": api_manifest(5), "dry_run": true }),
        )
        .await;
    assert_eq!(out["dry_run"], true);
    let diff = out["diff"].as_str().unwrap();
    assert!(
        diff.contains("-  replicas: 3") && diff.contains("+  replicas: 5"),
        "{diff}"
    );
    assert!(
        !diff.contains("resourceVersion") && !diff.contains("managedFields"),
        "{diff}"
    );
    assert_eq!(out["objects"][0]["operation"], "update");
    assert_eq!(out["summary"], "update deployment/api: +1 −1 lines");
    no_secret(&out);
    assert_eq!(
        k.fake.get("Deployment", "default", "api").unwrap()["spec"]["replicas"],
        3
    );
    assert!(k.fake.requests().iter().any(|r| r.starts_with("PATCH")
        && r.contains("dryRun=All")
        && r.contains("fieldManager=capstan")));

    // resource.diff is the same preview.
    let out = k
        .ok(
            "resource.diff",
            json!({ "context": "kind-dev", "manifest": api_manifest(5) }),
        )
        .await;
    assert!(out["diff"].as_str().unwrap().contains("+  replicas: 5"));

    let out = k
        .ok(
            "resource.apply",
            json!({ "context": "kind-dev", "manifest": api_manifest(5) }),
        )
        .await;
    assert_eq!(out["dry_run"], false);
    assert_eq!(
        k.fake.get("Deployment", "default", "api").unwrap()["spec"]["replicas"],
        5
    );

    // A new object in another namespace, from a multi-document manifest.
    let manifest = "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: new\n  namespace: payments\ndata:\n  a: b\n---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: cfg\ndata:\n  mode: fast\n";
    let out = k
        .ok(
            "resource.apply",
            json!({ "context": "kind-dev", "manifest": manifest, "dry_run": true }),
        )
        .await;
    assert_eq!(out["objects"][0]["operation"], "create");
    assert_eq!(out["objects"][0]["namespace"], "payments");
    assert_eq!(out["objects"][1]["operation"], "unchanged");
}

/// A ConfigMap as `kubectl create` leaves it: every field owned by
/// another field manager.
fn web_config(k: &common::Kube, feature: &str) {
    k.fake.put_as(
        "kubectl-create",
        json!({ "apiVersion": "v1", "kind": "ConfigMap",
            "metadata": { "name": "web-config", "namespace": "default" },
            "data": { "feature_x": feature, "mode": "fast" } }),
    );
}

const WEB_CONFIG_ON: &str = "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: web-config\ndata:\n  feature_x: \"on\"\n  mode: fast\n";

#[tokio::test(flavor = "multi_thread")]
async fn apply_takes_over_fields_other_managers_own() {
    let k = Kube::new();
    web_config(&k, "off");
    let out = k
        .ok(
            "resource.apply",
            json!({ "context": "kind-dev", "manifest": WEB_CONFIG_ON, "dry_run": true }),
        )
        .await;
    let diff = out["diff"].as_str().unwrap();
    assert!(
        diff.contains("-  feature_x: \"off\"") && diff.contains("+  feature_x: \"on\""),
        "{diff}"
    );
    assert_eq!(
        out["objects"][0]["takes_over"],
        json!([{ "manager": "kubectl-create", "fields": [".data.feature_x"] }])
    );
    assert_eq!(
        out["summary"],
        "update configmap/web-config: +1 −1 lines; takes over .data.feature_x of \
         configmap/web-config from kubectl-create"
    );
    let unchanged = |k: &common::Kube| {
        k.fake.get("ConfigMap", "default", "web-config").unwrap()["data"]["feature_x"].clone()
    };
    assert_eq!(unchanged(&k), "off");

    let out = k
        .ok(
            "resource.apply",
            json!({ "context": "kind-dev", "manifest": WEB_CONFIG_ON }),
        )
        .await;
    assert_eq!(out["dry_run"], false);
    assert_eq!(
        out["objects"][0]["takes_over"][0]["manager"],
        "kubectl-create"
    );
    assert_eq!(unchanged(&k), "on");
    assert_eq!(
        k.fake
            .owner("ConfigMap", "default", "web-config", ".data.feature_x")
            .as_deref(),
        Some("capstan")
    );
    // A field with the same value is shared, not taken over.
    assert_eq!(
        k.fake
            .owner("ConfigMap", "default", "web-config", ".data.mode")
            .as_deref(),
        Some("capstan")
    );
    // Applied again: nothing to take over.
    let out = k
        .ok(
            "resource.apply",
            json!({ "context": "kind-dev", "manifest": WEB_CONFIG_ON, "dry_run": true }),
        )
        .await;
    assert!(out["objects"][0].get("takes_over").is_none(), "{out}");
    assert_eq!(out["objects"][0]["operation"], "unchanged");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agents_apply_shows_the_takeover_and_applies_only_what_was_approved() {
    let k = Kube::interactive();
    web_config(&k, "off");
    let apply = || {
        let registry = std::sync::Arc::clone(&k.registry);
        tokio::spawn(async move {
            registry
                .invoke(windlass_core::action::Invocation::new(
                    "resource.apply",
                    json!({ "context": "kind-dev", "manifest": WEB_CONFIG_ON }),
                    mcp(),
                ))
                .await
        })
    };

    // The card shows the real diff and what it takes over.
    let call = apply();
    let pending = k.pending().await;
    let target = pending
        .context
        .as_ref()
        .unwrap()
        .target
        .as_ref()
        .unwrap()
        .to_json();
    let change = target["change"].as_str().unwrap();
    assert!(
        change.contains("takes over .data.feature_x of configmap/web-config from kubectl-create"),
        "{change}"
    );
    assert!(!change.contains("no preview"), "{change}");
    let detail = target["detail"].as_str().unwrap();
    assert!(detail.contains("+  feature_x: \"on\""), "{detail}");
    k.allow(&pending);
    let out = call.await.unwrap().unwrap();
    assert_eq!(out["dry_run"], false);
    assert_eq!(
        k.fake.get("ConfigMap", "default", "web-config").unwrap()["data"]["feature_x"],
        "on"
    );

    // Someone changes the object while the user looks at the card: the
    // approved diff is no longer what the apply would do.
    web_config(&k, "off");
    let call = apply();
    let pending = k.pending().await;
    k.fake.put_as(
        "helm",
        json!({ "apiVersion": "v1", "kind": "ConfigMap",
            "metadata": { "name": "web-config", "namespace": "default" },
            "data": { "feature_x": "off", "mode": "slow" } }),
    );
    k.allow(&pending);
    let err = call.await.unwrap().unwrap_err();
    assert_eq!(
        err.code,
        windlass_core::action::ErrorCode::Conflict,
        "{err}"
    );
    assert!(err.message.contains("dry-run and apply again"), "{err}");
    let live = k.fake.get("ConfigMap", "default", "web-config").unwrap();
    assert_eq!(live["data"], json!({ "feature_x": "off", "mode": "slow" }));
}

#[tokio::test(flavor = "multi_thread")]
async fn secret_diffs_and_audit_lines_are_masked() {
    let k = Kube::new();
    let manifest = format!(
        "apiVersion: v1\nkind: Secret\nmetadata:\n  name: db\ndata:\n  password: {DB_PASSWORD_B64}\n  token: bmV3LXRva2Vu\n"
    );
    let out = k
        .ok(
            "resource.diff",
            json!({ "context": "kind-dev", "manifest": manifest }),
        )
        .await;
    no_secret(&out);
    let diff = out["diff"].as_str().unwrap();
    assert!(!diff.contains("bmV3LXRva2Vu"), "{diff}");
    assert!(diff.contains("+  token: •••• (changed)"), "{diff}");
    // The audit line keeps the call, not the values.
    let audit = k.audit.0.lock().unwrap().clone();
    let line = audit.iter().find(|r| r.action == "resource.diff").unwrap();
    let text = serde_json::to_string(&line.input).unwrap();
    assert!(
        !text.contains(DB_PASSWORD_B64) && !text.contains("bmV3LXRva2Vu"),
        "{text}"
    );
    assert!(text.contains("password"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn scale_restart_undo_and_delete() {
    let k = Kube::new();
    let out = k
        .ok(
            "workload.scale",
            json!({ "context": "kind-dev", "kind": "deployment", "name": "api", "replicas": 1 }),
        )
        .await;
    assert_eq!(
        (out["from"].as_i64(), out["to"].as_i64()),
        (Some(3), Some(1))
    );
    assert_eq!(
        k.fake.get("Deployment", "default", "api").unwrap()["spec"]["replicas"],
        1
    );
    let err = k
        .call(
            user(),
            "workload.scale",
            json!({ "context": "kind-dev", "kind": "pod", "name": "api-2-a", "replicas": 1 }),
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("not one of"), "{err:?}");

    let out = k
        .ok(
            "workload.restart",
            json!({ "context": "kind-dev", "kind": "deploy", "name": "api" }),
        )
        .await;
    let at = out["restarted_at"].as_str().unwrap();
    let live = k.fake.get("Deployment", "default", "api").unwrap();
    assert_eq!(
        live["spec"]["template"]["metadata"]["annotations"]["kubectl.kubernetes.io/restartedAt"],
        at
    );

    let out = k
        .ok(
            "rollout.undo",
            json!({ "context": "kind-dev", "name": "api" }),
        )
        .await;
    assert_eq!(out["summary"], "revision 2 → 1, images api:1.1 → api:1.0");
    let live = k.fake.get("Deployment", "default", "api").unwrap();
    assert_eq!(
        live["spec"]["template"]["spec"]["containers"][0]["image"],
        "api:1.0"
    );
    assert!(
        live["spec"]["template"]["metadata"]["labels"]
            .get("pod-template-hash")
            .is_none()
    );

    let out = k
        .ok(
            "resource.delete",
            json!({ "context": "kind-dev", "kind": "cm", "name": "cfg" }),
        )
        .await;
    assert_eq!(out["deleted"], json!(["cfg"]));
    assert!(k.fake.get("ConfigMap", "default", "cfg").is_none());
    let out = k
        .ok(
            "resource.delete",
            json!({ "context": "kind-dev", "kind": "pods", "selector": "app=api" }),
        )
        .await;
    assert_eq!(out["deleted"], json!(["api-2-a", "api-2-b"]));
    let err = k
        .call(
            user(),
            "resource.delete",
            json!({ "context": "kind-dev", "kind": "cm", "name": "cfg" }),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, windlass_core::action::ErrorCode::NotFound);
}

#[tokio::test(flavor = "multi_thread")]
async fn logs_and_events() {
    let k = Kube::new();
    let out = k
        .ok(
            "log.read",
            json!({ "context": "kind-dev", "name": "api-2-a", "tail": 1 }),
        )
        .await;
    assert_eq!(out["text"], "api-2-a ERROR db timeout\n");
    let out = k
        .ok(
            "log.read",
            json!({ "context": "kind-dev", "name": "deployment/api", "grep": "error" }),
        )
        .await;
    assert_eq!(out["pods"], json!(["api-2-a", "api-2-b"]));
    assert_eq!(
        out["text"],
        "[api-2-a] api-2-a ERROR db timeout\n[api-2-b] api-2-b ERROR db timeout\n"
    );
    let out = k
        .ok(
            "log.read",
            json!({ "context": "kind-dev", "name": "api-2-b", "previous": true }),
        )
        .await;
    assert_eq!(out["text"], "api-2-b panicked\n");
    assert!(
        k.fake
            .requests()
            .iter()
            .any(|r| r.contains("/log?") && r.contains("tailLines=200"))
    );

    let out = k.ok("event.list", json!({ "context": "kind-dev" })).await;
    assert_eq!(
        out["rows"][0].as_array().unwrap()[..3],
        [
            json!("Normal"),
            json!("ScalingReplicaSet"),
            json!("deployment/api")
        ]
    );
    let out = k
        .ok(
            "resource.get",
            json!({ "context": "kind-dev", "kind": "deploy", "name": "api", "events": true }),
        )
        .await;
    assert_eq!(out["events"]["rows"].as_array().unwrap().len(), 1);
    let out = k
        .ok(
            "event.list",
            json!({ "context": "kind-dev", "object": "pod/api-2-a" }),
        )
        .await;
    assert!(out["rows"].as_array().unwrap().is_empty());
}

/// Tags are bound to where a context points: a repointed context loses
/// them (a stale prod tag still counts), and the prod heuristics are back.
#[tokio::test(flavor = "multi_thread")]
async fn tags_follow_the_fingerprint() {
    let k = Kube::new();
    let row = |out: &Value, name: &str| {
        out["contexts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap()
            .clone()
    };
    // The user says eks-production isn't prod, and tags kind-dev.
    let out = k
        .ok(
            "context.tag",
            json!({ "context": "eks-production", "tags": [] }),
        )
        .await;
    assert_eq!(out["prod"], false);
    k.ok(
        "context.tag",
        json!({ "context": "kind-dev", "tags": ["dev"], "protected_namespaces": ["shop"] }),
    )
    .await;
    let text = std::fs::read_to_string(&k.config).unwrap();
    assert!(text.starts_with("# the test's\n"), "{text}");
    // An agent can't untag (fixed rule), nor read the values.
    let err = k
        .call(
            mcp(),
            "context.tag",
            json!({ "context": "shop", "tags": [] }),
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("only the user tags"), "{err:?}");

    let out = k.ok("context.list", json!({})).await;
    assert_eq!(row(&out, "kind-dev")["tags"], json!(["dev"]));
    assert!(
        row(&out, "kind-dev")["protected_namespaces"]
            .as_array()
            .unwrap()
            .contains(&json!("shop"))
    );

    // Repoint all three (same fake, another URL: another fingerprint).
    let other = k.fake.url().replace("127.0.0.1", "localhost");
    for (ctx, _) in common::CONTEXTS {
        k.repoint(ctx, &other);
    }
    let out = k.ok("context.list", json!({})).await;
    let dev = row(&out, "kind-dev");
    assert_eq!(
        (dev["stale"].clone(), dev["tags"].clone()),
        (json!(true), json!([]))
    );
    assert!(
        !dev["protected_namespaces"]
            .as_array()
            .unwrap()
            .contains(&json!("shop"))
    );
    let shop = row(&out, "shop");
    assert_eq!(
        (shop["prod"].clone(), shop["stale"].clone()),
        (json!(true), json!(true)),
        "stale prod still counts"
    );
    let eks = row(&out, "eks-production");
    assert_eq!(eks["prod"], true, "the untag no longer applies: {eks}");

    // And the policy sees it: a change on eks-production asks every time again.
    let test = k
        .ok(
            "policy.test",
            json!({ "caller": "mcp:x", "action": "workload.restart",
            "input": { "context": "eks-production", "kind": "deployment", "name": "api" } }),
        )
        .await;
    assert_eq!(test["rule"], "builtin:prod-changes", "{test}");
}
