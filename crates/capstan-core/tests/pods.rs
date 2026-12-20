//! `pod.exec` and the port forwards, against the fake API's exec and
//! port-forward streams (kube's own WebSocket client on both ends).

#![allow(clippy::unwrap_used)]

mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use common::{DB_PASSWORD, Kube, mcp, user};
use serde_json::{Value, json};
use windlass_core::action::{BackgroundWork, ErrorCode};

/// A pod serving on a named port, with credentials in its environment,
/// and a Service in front of it.
fn web(k: &Kube) {
    k.fake.put(json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": { "name": "web-1", "namespace": "default", "labels": { "app": "web" },
            "annotations": { "kubectl.kubernetes.io/default-container": "web" } },
        "spec": { "containers": [
            { "name": "sidecar", "image": "envoy" },
            { "name": "web", "image": "web:1",
              "ports": [{ "name": "http", "containerPort": 8080 }],
              "env": [
                { "name": "DB_PASSWORD", "value": DB_PASSWORD },
                { "name": "MODE", "value": "fast" },
                { "name": "API_TOKEN", "valueFrom": { "secretKeyRef": { "name": "db", "key": "token" } } },
              ] },
        ] },
        "status": { "phase": "Running", "conditions": [{ "type": "Ready", "status": "True" }] },
    }));
    k.fake.put(json!({
        "apiVersion": "v1", "kind": "Service",
        "metadata": { "name": "web", "namespace": "default" },
        "spec": { "selector": { "app": "web" }, "ports": [{ "port": 80, "targetPort": "http" }] },
    }));
}

async fn exec(k: &Kube, input: Value) -> Value {
    let mut input = input;
    input["context"] = json!("kind-dev");
    k.ok("pod.exec", input).await
}

#[tokio::test(flavor = "multi_thread")]
async fn exec_runs_a_command_and_masks_secrets() {
    let k = Kube::new();
    web(&k);

    let out = exec(
        &k,
        json!({ "name": "api-2-a", "command": ["echo", "hello", "world"] }),
    )
    .await;
    assert_eq!(
        (
            out["stdout"].as_str(),
            out["exit_code"].as_i64(),
            out["container"].as_str()
        ),
        (Some("hello world\n"), Some(0), Some("api")),
        "{out}"
    );
    assert!(
        k.fake
            .requests()
            .iter()
            .any(|r| r.contains("/pods/api-2-a/exec?") && r.contains("command=echo&command=hello")),
        "{:?}",
        k.fake.requests()
    );

    // The default container, and the environment's secrets masked: the
    // literal password, and the Secret's token through its reference.
    let out = exec(&k, json!({ "name": "web-1", "command": ["env"] })).await;
    let stdout = out["stdout"].as_str().unwrap();
    assert_eq!(out["container"], "web");
    assert!(
        !stdout.contains(DB_PASSWORD) && !stdout.contains("secret-token"),
        "{stdout}"
    );
    assert!(
        stdout.contains("API_TOKEN=••••") && stdout.contains("DB_PASSWORD=••••"),
        "{stdout}"
    );
    assert!(stdout.contains("MODE=fast"), "{stdout}");
    assert!(out["masked"].as_u64().unwrap() >= 2, "{out}");

    // A workload's pod, exit codes and stderr.
    let out = exec(
        &k,
        json!({ "name": "deployment/api", "command": ["hostname"] }),
    )
    .await;
    assert_eq!(out["stdout"], "api-2-a\n", "{out}");
    let out = exec(&k, json!({ "name": "api-2-a", "command": ["exit", "3"] })).await;
    assert_eq!(out["exit_code"], 3, "{out}");
    let out = exec(
        &k,
        json!({ "name": "api-2-a", "command": ["fail", "boom"] }),
    )
    .await;
    assert_eq!(
        (out["exit_code"].as_i64(), out["stderr"].as_str()),
        (Some(1), Some("boom\n"))
    );

    // stdin in, never in the audit log.
    let out = exec(
        &k,
        json!({ "name": "api-2-a", "command": ["cat"], "stdin": "line one\nline two\n" }),
    )
    .await;
    assert_eq!(out["stdout"], "line one\nline two\n", "{out}");
    let audit = k.audit.0.lock().unwrap().clone();
    let line = serde_json::to_string(audit.iter().rev().find(|r| r.action == "pod.exec").unwrap())
        .unwrap();
    assert!(!line.contains("line one"), "{line}");
    assert!(line.contains("•••• (18 bytes)"), "{line}");

    // Bounded output.
    let out = exec(
        &k,
        json!({ "name": "api-2-a", "command": ["seq", "30000"] }),
    )
    .await;
    assert_eq!(out["truncated"], true);
    assert_eq!(out["stdout"].as_str().unwrap().len(), 64 * 1024);

    // Bounded time: what came before is kept.
    let started = Instant::now();
    let out = exec(
        &k,
        json!({ "name": "api-2-a", "command": ["sleep", "20"], "timeout": "1s" }),
    )
    .await;
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(
        (out["timed_out"].as_bool(), out.get("exit_code")),
        (Some(true), None),
        "{out}"
    );

    // Failures, said plainly.
    for (input, code, says) in [
        (
            json!({ "name": "api-2-a", "command": ["nope"] }),
            ErrorCode::Failed,
            "executable file not found",
        ),
        (
            json!({ "name": "api-2-a", "container": "db", "command": ["ls"] }),
            ErrorCode::InvalidInput,
            "has no container \"db\"",
        ),
        (
            json!({ "name": "gone", "command": ["ls"] }),
            ErrorCode::NotFound,
            "gone",
        ),
        (
            json!({ "name": "api-2-a", "command": [] }),
            ErrorCode::InvalidInput,
            "",
        ),
        (
            json!({ "name": "api-2-a", "command": ["ls"], "timeout": "2h" }),
            ErrorCode::InvalidInput,
            "at most 10 min",
        ),
    ] {
        let mut input = input;
        input["context"] = json!("kind-dev");
        let err = k.call(user(), "pod.exec", input.clone()).await.unwrap_err();
        assert_eq!(err.code, code, "{input}: {err:?}");
        assert!(err.message.contains(says), "{input}: {err:?}");
    }
}

/// An HTTP GET through a local address; the response's text.
fn get(address: &str) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(address)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.write_all(b"GET /health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")?;
    let mut text = String::new();
    stream.read_to_string(&mut text)?;
    Ok(text)
}

async fn get_async(address: String) -> std::io::Result<String> {
    tokio::task::spawn_blocking(move || get(&address))
        .await
        .unwrap()
}

async fn eventually(what: &str, mut probe: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !probe().await {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn forwards_run_until_stopped() {
    let k = Kube::new();
    web(&k);
    let work = k.registry.services().get::<BackgroundWork>().unwrap();
    assert!(work.busy().is_empty());

    // A Service: its port 80 targets the pod's named port 8080.
    let out = k
        .ok(
            "port.forward",
            json!({ "context": "kind-dev", "name": "svc/web" }),
        )
        .await;
    assert_eq!(
        (
            out["target"].as_str(),
            out["port"].as_u64(),
            out["pod"].as_str(),
            out["pod_port"].as_u64()
        ),
        (Some("service/web"), Some(80), Some("web-1"), Some(8080)),
        "{out}"
    );
    assert_eq!(out["reused"], false);
    let address = out["address"].as_str().unwrap().to_owned();
    assert!(address.starts_with("127.0.0.1:"), "{out}");
    assert_eq!(out["url"], format!("http://{address}"));
    assert_eq!(out["started_by"], "you");
    let id = out["id"].as_str().unwrap().to_owned();

    let page = get_async(address.clone()).await.unwrap();
    assert!(page.starts_with("HTTP/1.1 200 OK"), "{page}");
    assert!(
        page.contains("hello from web-1:8080\nGET /health HTTP/1.1"),
        "{page}"
    );
    // Twice: each connection gets its own stream.
    assert!(
        get_async(address.clone())
            .await
            .unwrap()
            .contains("hello from web-1:8080")
    );

    // The same forward again is the running one; the daemon is busy.
    let again = k
        .ok(
            "port.forward",
            json!({ "context": "kind-dev", "name": "svc/web", "port": 80 }),
        )
        .await;
    assert_eq!(
        (again["id"].as_str(), again["reused"].as_bool()),
        (Some(id.as_str()), Some(true))
    );
    assert_eq!(
        work.busy(),
        [format!("port forward service/web on kind-dev at {address}")]
    );
    let list = k.ok("port.list", json!({})).await;
    let forwards = list["forwards"].as_array().unwrap();
    assert_eq!(forwards.len(), 1, "{list}");
    assert_eq!(forwards[0]["connections"], 2, "{list}");
    // Anyone may look (another app through the mesh, an MCP client).
    let seen = k
        .call(mcp(), "port.list", json!({ "context": "kind-dev" }))
        .await
        .unwrap();
    assert_eq!(seen["forwards"][0]["id"], id.as_str());

    // Stopped: the port closes.
    let out = k.ok("port.stop", json!({ "id": id })).await;
    assert_eq!(out["stopped"][0]["stopped"], "stopped by you", "{out}");
    eventually("the port to close", async || {
        get_async(address.clone()).await.is_err()
    })
    .await;
    assert!(work.busy().is_empty());
    let list = k.ok("port.list", json!({ "stopped": true })).await;
    assert_eq!(list["forwards"], json!([]));
    assert_eq!(list["stopped"][0]["id"], id.as_str());
    let err = k
        .call(user(), "port.stop", json!({ "id": id }))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
}

#[tokio::test(flavor = "multi_thread")]
async fn forwards_end_with_their_pod_or_when_idle() {
    let k = Kube::new();
    web(&k);

    // A pod's port, named: then the pod goes away.
    let out = k
        .ok(
            "port.forward",
            json!({ "context": "kind-dev", "name": "web-1", "port": 8080 }),
        )
        .await;
    let id = out["id"].as_str().unwrap().to_owned();
    k.ok(
        "resource.delete",
        json!({ "context": "kind-dev", "kind": "pod", "name": "web-1" }),
    )
    .await;
    eventually("the forward to see its pod gone", async || {
        k.ok("port.list", json!({})).await["forwards"] == json!([])
    })
    .await;
    let list = k.ok("port.list", json!({ "stopped": true })).await;
    assert_eq!(list["stopped"][0]["id"], id.as_str());
    assert_eq!(list["stopped"][0]["stopped"], "pod web-1 is gone", "{list}");

    // Idle.
    web(&k);
    let out = k
        .ok(
            "port.forward",
            json!({ "context": "kind-dev", "name": "pod/web-1", "idle_timeout": "1s" }),
        )
        .await;
    assert_eq!(out["pod_port"], 8080, "the first declared port: {out}");
    eventually("the idle forward to stop", async || {
        k.ok("port.list", json!({})).await["forwards"] == json!([])
    })
    .await;
    let list = k.ok("port.list", json!({ "stopped": true })).await;
    assert_eq!(
        list["stopped"][0]["stopped"], "no connection for 1 s",
        "{list}"
    );

    // A port the pod doesn't serve: the connection says why.
    let out = k
        .ok(
            "port.forward",
            json!({ "context": "kind-dev", "name": "web-1", "port": 9999 }),
        )
        .await;
    let address = out["address"].as_str().unwrap().to_owned();
    let _ = get_async(address).await;
    eventually("the connection's error", async || {
        k.ok("port.list", json!({})).await["forwards"][0]["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("connection refused"))
    })
    .await;

    // Bad requests.
    for (input, code, says) in [
        (
            json!({ "name": "svc/web", "port": 81 }),
            ErrorCode::InvalidInput,
            "has no port 81: it has 80",
        ),
        (
            json!({ "name": "api-2-a" }),
            ErrorCode::InvalidInput,
            "declares no container port",
        ),
        (
            json!({ "name": "deployment/nope", "port": 1 }),
            ErrorCode::NotFound,
            "",
        ),
        (
            json!({ "name": "web-1", "local_port": out["local_port"] }),
            ErrorCode::Conflict,
            "can't listen",
        ),
        (
            json!({ "name": "web-1", "idle_timeout": "25h" }),
            ErrorCode::InvalidInput,
            "at most 24 h",
        ),
    ] {
        let mut input = input;
        input["context"] = json!("kind-dev");
        let err = k
            .call(user(), "port.forward", input.clone())
            .await
            .unwrap_err();
        assert_eq!(err.code, code, "{input}: {err:?}");
        assert!(err.message.contains(says), "{input}: {err:?}");
    }
    k.ok("port.stop", json!({ "all": true })).await;
    assert_eq!(k.ok("port.list", json!({})).await["forwards"], json!([]));
}
