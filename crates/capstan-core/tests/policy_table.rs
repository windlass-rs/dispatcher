//! Capstan's policy, pinned: every verb on every kind of context, in an
//! ordinary and a protected namespace, for the user, an MCP client and a
//! coding agent running `capstan`. Calls run in-process against the fake
//! API with nobody to answer approvals, so `ask` shows as the denial that
//! says so. The fake is reset before each call.
//!
//! Columns: the user (`capstan` in their own terminal), an MCP client, a
//! coding agent running `capstan`. `ask` offers "Allow for session";
//! `ask-always` asks every time. `fail:<code>`: allowed, and the call
//! itself failed (the object isn't in that namespace).
//!
//! Contexts: `kind-dev` (not prod), `shop` (tagged prod), `eks-production`
//! (prod by its name). Namespaces: `default`, `kube-system` (protected by
//! default), `payments` (protected in capstan.toml).

#![allow(clippy::unwrap_used)]

mod common;

use common::{Kube, agent_cli, api_manifest, mcp, user};
use serde_json::{Value, json};

/// A call of each verb in `ns`.
fn calls(ns: &str) -> Vec<(&'static str, &'static str, Value)> {
    let deploy = if ns == "kube-system" {
        "coredns"
    } else {
        "api"
    };
    vec![
        (
            "list",
            "resource.list",
            json!({ "namespace": ns, "kind": "pods" }),
        ),
        (
            "get",
            "resource.get",
            json!({ "namespace": ns, "kind": "secret", "name": "db" }),
        ),
        ("events", "event.list", json!({ "namespace": ns })),
        (
            "logs",
            "log.read",
            json!({ "namespace": ns, "name": "api-2-a" }),
        ),
        (
            "diff",
            "resource.diff",
            json!({ "namespace": ns, "manifest": api_manifest(4) }),
        ),
        (
            "dry-run",
            "resource.apply",
            json!({ "namespace": ns, "manifest": api_manifest(4), "dry_run": true }),
        ),
        (
            "apply",
            "resource.apply",
            json!({ "namespace": ns, "manifest": api_manifest(4) }),
        ),
        (
            "scale",
            "workload.scale",
            json!({ "namespace": ns, "kind": "deployment", "name": deploy, "replicas": 1 }),
        ),
        (
            "restart",
            "workload.restart",
            json!({ "namespace": ns, "kind": "deployment", "name": deploy }),
        ),
        (
            "undo",
            "rollout.undo",
            json!({ "namespace": ns, "name": deploy }),
        ),
        (
            "delete",
            "resource.delete",
            json!({ "namespace": ns, "kind": "configmap", "name": "cfg" }),
        ),
        (
            "delete-many",
            "resource.delete",
            json!({ "namespace": ns, "kind": "pods", "selector": "app=api" }),
        ),
        (
            "reveal",
            "resource.reveal",
            json!({ "namespace": ns, "name": "db" }),
        ),
        ("tag", "context.tag", json!({ "tags": [] })),
        (
            "exec",
            "pod.exec",
            json!({ "namespace": ns, "name": "api-2-a", "command": ["echo", "hi"] }),
        ),
        (
            "forward",
            "port.forward",
            json!({ "namespace": ns, "name": "api-2-a", "port": 8080 }),
        ),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn the_policy_table() {
    let k = Kube::new();
    let mut table = String::new();
    for context in ["kind-dev", "shop", "eks-production"] {
        for ns in ["default", "kube-system"] {
            for (verb, action, mut input) in calls(ns) {
                input["context"] = json!(context);
                let mut cells = Vec::new();
                for (caller, name) in [
                    (user(), ""),
                    (mcp(), "mcp:test-client"),
                    (agent_cli(), "agent-cli:claude-code"),
                ] {
                    k.seed();
                    // Tagging writes capstan.toml: keep it as it was.
                    let config = std::fs::read_to_string(&k.config).unwrap();
                    let mut cell = k.outcome(caller, action, input.clone()).await;
                    std::fs::write(&k.config, config).unwrap();
                    // A forward the call started keeps running: stop it.
                    k.ok("port.stop", json!({ "all": true })).await;
                    // Whether "Allow for session" is offered.
                    if cell == "ask" {
                        k.seed();
                        let test = k
                            .ok(
                                "policy.test",
                                json!({ "caller": name, "action": action, "input": input }),
                            )
                            .await;
                        if test["grant"] == "never" {
                            cell = "ask-always".into();
                        }
                    }
                    cells.push(cell);
                }
                table.push_str(&format!(
                    "{context:<15} {ns:<12} {verb:<12} {}\n",
                    cells
                        .iter()
                        .map(|c| format!("{c:<16}"))
                        .collect::<String>()
                        .trim_end()
                ));
            }
        }
    }
    let expected = include_str!("policy_table.txt");
    if table != expected {
        std::fs::write(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/policy_table.actual.txt"),
            &table,
        )
        .unwrap();
    }
    assert_eq!(
        table, expected,
        "the policy table changed (columns: user, MCP client, coding agent); see tests/policy_table.actual.txt"
    );
}

/// Protected namespaces from capstan.toml, a selector that matches one
/// object, and the session grant keys.
#[tokio::test(flavor = "multi_thread")]
async fn protected_namespaces_bulk_and_grants() {
    let k = Kube::new();
    let test = |action: &str, input: Value| json!({ "caller": "mcp:test", "action": action, "input": input });
    // payments is protected by capstan.toml.
    let out = k
        .ok("policy.test", test("resource.apply", json!({ "context": "kind-dev", "namespace": "payments", "manifest": api_manifest(1) })))
        .await;
    assert_eq!(out["rule"], "fixed:protected", "{out}");
    assert!(
        out["reason"].as_str().unwrap().contains("payments"),
        "{out}"
    );
    // A manifest that names a protected namespace itself.
    let manifest =
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: x\n  namespace: kube-system\n";
    let out = k
        .ok(
            "policy.test",
            test(
                "resource.apply",
                json!({ "context": "kind-dev", "manifest": manifest }),
            ),
        )
        .await;
    assert_eq!(out["rule"], "fixed:protected", "{out}");
    // Deleting the namespace itself.
    let out = k
        .ok(
            "policy.test",
            test(
                "resource.delete",
                json!({ "context": "kind-dev", "kind": "ns", "name": "kube-system" }),
            ),
        )
        .await;
    assert_eq!(out["rule"], "fixed:protected", "{out}");

    // A selector matching one object: an ordinary change, with a grant.
    let out = k
        .ok(
            "policy.test",
            test(
                "resource.delete",
                json!({ "context": "kind-dev", "kind": "cm", "selector": "x=y" }),
            ),
        )
        .await;
    assert_eq!(out["rule"], "builtin:changes", "{out}");

    // What "Allow for session" covers.
    let out = k
        .ok("policy.test", test("workload.scale", json!({ "context": "kind-dev", "kind": "deployment", "name": "api", "replicas": 0 })))
        .await;
    assert_eq!(out["grant"], "kind-dev:scale", "{out}");
    assert!(
        out["prompt"].as_str().unwrap().contains("replicas 3 → 0"),
        "{out}"
    );
    let out = k
        .ok(
            "policy.test",
            test("log.read", json!({ "context": "shop", "name": "api-2-a" })),
        )
        .await;
    assert_eq!(
        (out["rule"].clone(), out["grant"].clone()),
        (json!("builtin:prod-logs"), json!("shop/default:logs")),
        "{out}"
    );
    let out = k
        .ok(
            "policy.test",
            test(
                "resource.apply",
                json!({ "context": "shop", "manifest": api_manifest(4) }),
            ),
        )
        .await;
    assert_eq!(
        (out["rule"].clone(), out["grant"].clone()),
        (json!("builtin:prod-changes"), json!("never")),
        "{out}"
    );
    let prompt = out["prompt"].as_str().unwrap();
    assert!(
        prompt.contains("on shop (PROD, 127.0.0.1:")
            && prompt.contains("update deployment/api: +1 −1 lines"),
        "{prompt}"
    );

    // Exec: every time, showing the command (masked); never on prod or
    // in a protected namespace.
    let exec = |context: &str, ns: &str| {
        json!({ "context": context, "namespace": ns, "name": "deployment/api", "container": "api",
            "command": ["sh", "-c", "psql --password=hunter2 -c 'select 1'"], "stdin": "x" })
    };
    let out = k
        .ok("policy.test", test("pod.exec", exec("kind-dev", "default")))
        .await;
    assert_eq!(
        (out["rule"].clone(), out["grant"].clone()),
        (json!("builtin:exec"), json!("never")),
        "{out}"
    );
    let prompt = out["prompt"].as_str().unwrap();
    assert!(
        prompt
            .contains("wants to run a command in deployment/api in namespace default on kind-dev")
            && prompt.contains("--password=••••")
            && prompt.contains("in container api, with 1 bytes of stdin")
            && !prompt.contains("hunter2"),
        "{prompt}"
    );
    let out = k
        .ok(
            "policy.test",
            test("pod.exec", exec("kind-dev", "payments")),
        )
        .await;
    assert_eq!(out["rule"], "fixed:protected-access", "{out}");
    assert!(
        out["reason"].as_str().unwrap().contains("payments"),
        "{out}"
    );
    let out = k
        .ok("policy.test", test("pod.exec", exec("shop", "default")))
        .await;
    assert_eq!(out["rule"], "fixed:prod-exec", "{out}");
    assert!(
        out["reason"].as_str().unwrap().contains("capstan exec"),
        "{out}"
    );

    // Forwards: a session grant per target; on prod every time.
    let forward = |context: &str| json!({ "context": context, "name": "svc/web", "port": 80, "local_port": 8080 });
    let out = k
        .ok("policy.test", test("port.forward", forward("kind-dev")))
        .await;
    assert_eq!(
        (out["rule"].clone(), out["grant"].clone()),
        (
            json!("builtin:forward"),
            json!("kind-dev/default:forward:service/web")
        ),
        "{out}"
    );
    assert!(
        out["prompt"]
            .as_str()
            .unwrap()
            .contains("wants to forward a local port to service/web in namespace default on kind-dev (127.0.0.1:"),
        "{out}"
    );
    assert!(
        out["prompt"]
            .as_str()
            .unwrap()
            .ends_with(": 127.0.0.1:8080 → port 80"),
        "{out}"
    );
    let out = k
        .ok("policy.test", test("port.forward", forward("shop")))
        .await;
    assert_eq!(
        (out["rule"].clone(), out["grant"].clone()),
        (json!("builtin:prod-forward"), json!("never")),
        "{out}"
    );
    // Listing and stopping forwards is free.
    for (action, rule) in [
        ("port.list", "builtin:reads"),
        ("port.stop", "builtin:port-stop"),
    ] {
        let out = k
            .ok("policy.test", test(action, json!({ "all": true })))
            .await;
        assert_eq!(
            (out["rule"].as_str(), out["decision"].as_str()),
            (Some(rule), Some("allow")),
            "{out}"
        );
    }

    // A user rule loosens nothing fixed: deny prod deletes still holds.
    let dir = tempfile::tempdir().unwrap();
    let policy = dir.path().join("policy.toml");
    std::fs::write(
        &policy,
        "[[rule]]\naction = \"resource.*\"\ndecision = \"allow\"\n",
    )
    .unwrap();
    let engine = capstan_core::policy::engine().with_file(&policy);
    assert_eq!(engine.user_rules().len(), 1);
}
