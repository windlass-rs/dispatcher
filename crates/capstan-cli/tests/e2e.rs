//! `capstan` end to end, against the fake Kubernetes API: the user's own
//! commands, an agent waiting for approvals in the daemon, and MCP.
//!
//! Each test has a temp `HOME`, kubeconfig, capstan.toml, policy file,
//! audit log and windlass home (`XDG_*` and agent variables cleared), its
//! own socket and an empty `PATH`. The daemon is stopped (or killed) when
//! the test ends. Never the user's kubeconfig.

#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::time::{Duration, Instant};

use capstan_core::fake::FakeApi;
use serde_json::{Value, json};
use tempfile::TempDir;
use windlass_cli::AgentDetector;

const CONTEXTS: &[(&str, &str)] = &[
    ("kind-dev", "dev-user"),
    ("shop", "shop-user"),
    ("eks-production", "ops"),
];

struct Sandbox {
    fake: FakeApi,
    dir: TempDir,
    socket: PathBuf,
    kubeconfig: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let fake = FakeApi::start();
        let dir = tempfile::tempdir().unwrap();
        let kubeconfig = dir.path().join("kubeconfig");
        std::fs::write(&kubeconfig, fake.kubeconfig(CONTEXTS)).unwrap();
        std::fs::write(
            dir.path().join("capstan.toml"),
            format!(
                "[contexts.shop]\nserver = \"{}\"\nuser = \"shop-user\"\ntags = [\"prod\"]\n",
                fake.url()
            ),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("deploy.yaml"),
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: api\nspec:\n  replicas: 5\n",
        )
        .unwrap();
        let s = Self {
            socket: dir.path().join("c.sock"),
            fake,
            dir,
            kubeconfig,
        };
        s.seed();
        s
    }

    fn seed(&self) {
        self.fake.clear();
        self.fake.put(json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": { "name": "api", "namespace": "default" },
            "spec": { "replicas": 3, "selector": { "matchLabels": { "app": "api" } },
                "template": { "metadata": { "labels": { "app": "api" } },
                    "spec": { "containers": [{ "name": "api", "image": "api:1.1" }] } } },
            "status": { "readyReplicas": 3 },
        }));
        self.fake.put(json!({
            "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
            "metadata": { "name": "db", "namespace": "default" },
            "data": { "password": "aHVudGVyMg==" },
        }));
        self.fake.put(json!({
            "apiVersion": "v1", "kind": "ConfigMap",
            "metadata": { "name": "cfg", "namespace": "default" },
            "data": { "mode": "fast" },
        }));
        self.fake.put(json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": { "name": "api-1", "namespace": "default", "labels": { "app": "api" } },
            "spec": { "containers": [{ "name": "api", "image": "api:1.1",
                "ports": [{ "containerPort": 8080 }],
                "env": [{ "name": "DB_PASSWORD", "valueFrom": { "secretKeyRef": { "name": "db", "key": "password" } } }] }] },
            "status": { "phase": "Running" },
        }));
    }

    /// `capstan --socket <socket>` as the user.
    fn capstan(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_capstan"));
        for var in AgentDetector::for_identity(&capstan_core::CAPSTAN).detection_vars() {
            cmd.env_remove(var);
        }
        // Linux CI sets XDG_* dirs, which win over HOME.
        for var in [
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            "XDG_DATA_HOME",
            "XDG_RUNTIME_DIR",
        ] {
            cmd.env_remove(var);
        }
        let p = |name: &str| self.dir.path().join(name);
        cmd.env_remove("CI")
            .env_remove("CAPSTAN_SOCKET")
            .env_remove("RUST_LOG")
            .env("HOME", p("home"))
            .env("KUBECONFIG", &self.kubeconfig)
            .env("WINDLASS_HOME", p("windlass"))
            .env("CAPSTAN_CONFIG", p("capstan.toml"))
            .env("CAPSTAN_AUDIT_LOG", p("audit.jsonl"))
            .env("CAPSTAN_POLICY_FILE", p("policy.toml"))
            .env("CAPSTAN_TEST_NO_RESPONDER_MS", "300")
            .env("PATH", "")
            .stdin(Stdio::null())
            .current_dir(self.dir.path())
            .arg("--socket")
            .arg(&self.socket);
        cmd
    }

    /// The same, as a coding agent.
    fn agent(&self) -> Command {
        let mut cmd = self.capstan();
        cmd.env("CAPSTAN_CALLER", "agent:claude-code");
        cmd
    }

    fn ok(&self, cmd: &mut Command) -> Output {
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{cmd:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.ok(self.capstan().args(args).arg("--json"));
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// The first pending approval, once there is one.
    fn pending(&self) -> Value {
        wait_for("an approval", || {
            self.json(&["approvals", "list"])["approvals"]
                .as_array()
                .unwrap()
                .first()
                .cloned()
        })
    }

    fn audit(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("audit.jsonl")).unwrap_or_default()
    }

    /// Starts the daemon and an approvals watcher (so asks wait).
    fn daemon_and_watcher(&self) -> Child {
        self.ok(self.capstan().args(["daemon", "start"]));
        let watcher = self
            .capstan()
            .args(["approvals", "watch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait_for("the watcher", || {
            let status = self.json(&["daemon", "status"]);
            (status["clients"].as_u64().unwrap() >= 2).then_some(())
        });
        watcher
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = self.capstan().args(["daemon", "stop"]).output();
        if let Some(Some(pid)) = windlass_daemon::lock_holder(&self.socket) {
            let _ = Command::new("/bin/kill")
                .args(["-9", &pid.to_string()])
                .output();
        }
    }
}

fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn text(out: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The user's own commands, in-process: the current context by default
/// (said on stderr), Secret values masked, revealed only by `reveal`.
#[test]
fn the_users_commands() {
    let s = Sandbox::new();
    let out = s.ok(s.capstan().args(["--no-daemon", "contexts"]));
    let (stdout, _) = text(&out);
    assert!(stdout.contains("CURRENT   NAME"), "{stdout}");
    assert!(stdout.contains("shop             PROD"), "{stdout}");

    let out = s.ok(s.capstan().args(["--no-daemon", "get", "deploy"]));
    let (stdout, stderr) = text(&out);
    assert!(stderr.contains("context: kind-dev"), "{stderr}");
    assert!(stdout.starts_with("NAME   READY"), "{stdout}");

    let out = s.ok(s.capstan().args(["--no-daemon", "get", "secret", "db"]));
    let (stdout, _) = text(&out);
    assert!(
        stdout.contains("password: ••••") && !stdout.contains("aHVudGVyMg"),
        "{stdout}"
    );
    let out = s.ok(s.capstan().args(["--no-daemon", "reveal", "db"]));
    assert_eq!(text(&out).0, "password=hunter2\n");

    let out = s.ok(s
        .capstan()
        .args(["--no-daemon", "apply", "-f", "deploy.yaml", "--dry-run"]));
    let (stdout, stderr) = text(&out);
    assert!(stdout.contains("+  replicas: 5"), "{stdout}");
    assert!(
        stderr.contains("dry run: update deployment/api: +1 −1 lines"),
        "{stderr}"
    );

    // An agent: no default context, no reveal, no tags.
    let out = s
        .agent()
        .args(["--no-daemon", "get", "pods"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).1.contains("--context"), "{:?}", text(&out));
    let out = s
        .agent()
        .args(["--no-daemon", "--context", "kind-dev", "reveal", "db"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!text(&out).0.contains("hunter2"));
    let out = s
        .agent()
        .args(["--no-daemon", "tag", "shop"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    // An agent's read needs no approval, and is masked too.
    let out = s.ok(s.agent().args([
        "--no-daemon",
        "--context",
        "shop",
        "get",
        "secret",
        "db",
        "-o",
        "json",
    ]));
    assert!(!text(&out).0.contains("aHVudGVyMg"));

    // The user untags a context whose name says prod.
    s.ok(s.capstan().args(["--no-daemon", "tag", "eks-production"]));
    let contexts = s.json(&["--no-daemon", "contexts"]);
    let eks = contexts["contexts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "eks-production")
        .unwrap()
        .clone();
    assert_eq!(eks["prod"], false, "{eks}");

    // Credentials never reach the audit log.
    let audit = s.audit();
    assert!(audit.contains("resource.reveal"), "{audit}");
    assert!(
        !audit.contains("token-") && !audit.contains("hunter2"),
        "{audit}"
    );
}

/// An agent's change on a non-prod context waits for the user's approval
/// in the daemon; on prod a delete is denied outright and an apply asks
/// every time, with the diff; a context repointed while waiting refuses
/// to run.
#[test]
fn an_agent_waits_for_approval_and_never_deletes_on_prod() {
    let s = Sandbox::new();
    // Prod delete: denied, daemon or not.
    let out = s
        .agent()
        .args(["--context", "shop", "delete", "cm", "cfg"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{:?}", text(&out));
    assert!(
        text(&out).1.contains("agents never delete there"),
        "{:?}",
        text(&out)
    );
    assert!(s.fake.get("ConfigMap", "default", "cfg").is_some());
    // Without a daemon nobody can answer: exit 3, saying how to fix it.
    let out = s
        .agent()
        .args(["--context", "kind-dev", "delete", "cm", "cfg"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{:?}", text(&out));
    assert!(
        text(&out).1.contains("capstan daemon start"),
        "{:?}",
        text(&out)
    );

    let mut watcher = s.daemon_and_watcher();

    // Non-prod delete: asks; allowed, it runs.
    let agent = s
        .agent()
        .args(["--context", "kind-dev", "delete", "cm", "cfg"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pending = s.pending();
    assert_eq!(pending["action"], "resource.delete");
    assert_eq!(pending["caller"]["kind"], "agent_cli");
    assert_eq!(pending["context"]["rule"], "builtin:changes");
    assert_eq!(pending["context"]["kube"]["change"], "delete configmap/cfg");
    // "Allow for session" covers this context and verb.
    assert_eq!(pending["grant_scope"], "kind-dev:delete");
    let id = pending["approval_id"].as_str().unwrap();
    s.ok(s.capstan().args(["approvals", "allow", id]));
    let out = agent.wait_with_output().unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    assert!(
        text(&out).1.contains("waiting for the user's approval"),
        "{:?}",
        text(&out)
    );
    assert!(s.fake.get("ConfigMap", "default", "cfg").is_none());

    // Prod apply: asks every time, with the diff; denied, it fails.
    let agent = s
        .agent()
        .args(["--context", "shop", "apply", "-f", "deploy.yaml"])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pending = s.pending();
    assert_eq!(pending["context"]["rule"], "builtin:prod-changes");
    assert_eq!(pending["grantable"], false);
    let kube = &pending["context"]["kube"];
    assert_eq!(kube["prod"], true);
    assert_eq!(kube["change"], "update deployment/api: +1 −1 lines");
    assert!(
        kube["detail"].as_str().unwrap().contains("+  replicas: 5"),
        "{kube}"
    );
    assert!(
        pending["summary"]
            .as_str()
            .unwrap()
            .contains("on shop (PROD"),
        "{pending}"
    );
    let id = pending["approval_id"].as_str().unwrap();
    s.ok(s
        .capstan()
        .args(["approvals", "deny", id, "--reason", "not today"]));
    let out = agent.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).1.contains("not today"));
    assert_eq!(
        s.fake.get("Deployment", "default", "api").unwrap()["spec"]["replicas"],
        3
    );

    // Repointed while waiting: the approved call refuses to run.
    let agent = s
        .agent()
        .args([
            "--context",
            "kind-dev",
            "scale",
            "deploy",
            "api",
            "--replicas",
            "0",
        ])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pending = s.pending();
    assert_eq!(pending["context"]["kube"]["change"], "replicas 3 → 0");
    let kubeconfig = std::fs::read_to_string(&s.kubeconfig).unwrap();
    let url = s.fake.url().to_owned();
    std::fs::write(
        &s.kubeconfig,
        kubeconfig.replacen(&url, &url.replace("127.0.0.1", "localhost"), 1),
    )
    .unwrap();
    let id = pending["approval_id"].as_str().unwrap();
    s.ok(s.capstan().args(["approvals", "allow", id]));
    let out = agent.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(text(&out).1.contains("now points at"), "{:?}", text(&out));
    assert_eq!(
        s.fake.get("Deployment", "default", "api").unwrap()["spec"]["replicas"],
        3
    );

    let _ = watcher.kill();
    let _ = watcher.wait();
}

/// A deny rule plus a syntax error in the user's policy file: the agent is
/// asked (saying why), not let through by the built-in rules; the user's
/// own commands keep working; fixing the file brings the deny back.
#[test]
fn an_invalid_policy_file_asks_agents_instead_of_dropping_their_denials() {
    let s = Sandbox::new();
    let policy = s.dir.path().join("policy.toml");
    let deny = "[[rule]]\nid = \"no-reads\"\naction = \"resource.*\"\ndecision = \"deny\"\n";
    std::fs::write(&policy, format!("{deny}[[rule\n")).unwrap();

    // The user is never asked.
    s.ok(s.capstan().args(["--no-daemon", "get", "deploy"]));
    let out = s.ok(s.capstan().args(["--no-daemon", "policy", "rules"]));
    let (stdout, _) = text(&out);
    assert!(
        stdout.contains("is INVALID, so agents are asked for everything"),
        "{stdout}"
    );
    assert!(stdout.contains("user:invalid-file"), "{stdout}");
    assert!(!stdout.contains("user:no-reads"), "{stdout}");

    // An agent's read, which the built-in rules would allow, asks: with
    // nobody to answer, exit 3.
    let out = s
        .agent()
        .args(["--no-daemon", "--context", "kind-dev", "get", "deploy"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{:?}", text(&out));

    // With an approvals watcher, the prompt says why.
    let mut watcher = s.daemon_and_watcher();
    let agent = s
        .agent()
        .args(["--context", "kind-dev", "get", "deploy"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pending = s.pending();
    assert_eq!(pending["context"]["rule"], "user:invalid-file", "{pending}");
    let reason = pending["context"]["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("your policy file is invalid, so agents are asked for everything"),
        "{reason}"
    );
    let id = pending["approval_id"].as_str().unwrap();
    s.ok(s.capstan().args(["approvals", "deny", id]));
    let out = agent.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{:?}", text(&out));

    // Fixed: the deny applies again.
    std::fs::write(&policy, deny).unwrap();
    let out = s
        .agent()
        .args(["--context", "kind-dev", "get", "deploy"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{:?}", text(&out));
    assert!(
        text(&out).1.contains("cannot run resource.list"),
        "{:?}",
        text(&out)
    );

    let _ = watcher.kill();
    let _ = watcher.wait();
}

/// `capstan mcp`, driven one request at a time.
struct Mcp {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Mcp {
    fn spawn(mut cmd: Command) -> Self {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
        }
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.stdin, "{message}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn call(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let mut line = String::new();
            assert_ne!(
                self.stdout.read_line(&mut line).unwrap(),
                0,
                "stdout closed"
            );
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                return message;
            }
        }
    }

    fn tool(&mut self, id: u64, name: &str, arguments: Value) -> (bool, Value) {
        let out = self.call(
            id,
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        let result = &out["result"];
        let Some(text) = result["content"][0]["text"].as_str() else {
            return (true, out);
        };
        let is_error = result["isError"].as_bool().unwrap_or(false);
        (
            is_error,
            serde_json::from_str(text).unwrap_or_else(|_| json!(text)),
        )
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// An MCP client, through the daemon `capstan mcp` starts: the 7 core
/// tools, masked Secrets, no reveal, and a prod delete denied.
#[test]
fn mcp_offers_seven_core_tools_and_masks_secrets() {
    let s = Sandbox::new();
    let mut cmd = s.capstan();
    cmd.arg("mcp");
    let mut mcp = Mcp::spawn(cmd);
    let init = mcp.call(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "test-client", "version": "1.0" }
        }),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "capstan");
    mcp.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));

    let list = mcp.call(2, "tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "context.list",
            "log.read",
            "port.forward",
            "port.stop",
            "resource.apply",
            "resource.get",
            "resource.list"
        ]
    );
    let apply = tools
        .iter()
        .find(|t| t["name"] == "resource.apply")
        .unwrap();
    assert!(
        apply["description"]
            .as_str()
            .unwrap()
            .contains("dry_run: true"),
        "{apply}"
    );

    let (err, out) = mcp.tool(
        3,
        "resource.get",
        json!({ "context": "shop", "kind": "secret", "name": "db" }),
    );
    assert!(!err, "{out}");
    let yaml = out["yaml"].as_str().unwrap();
    assert!(
        yaml.contains("password: ••••") && !yaml.contains("aHVudGVyMg"),
        "{yaml}"
    );
    let (err, out) = mcp.tool(
        4,
        "resource.reveal",
        json!({ "context": "shop", "name": "db" }),
    );
    assert!(err, "{out}");
    assert!(!out.to_string().contains("hunter2"));
    let (err, out) = mcp.tool(5, "resource.apply", json!({ "context": "shop", "manifest": "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: api\nspec:\n  replicas: 1\n", "dry_run": true }));
    assert!(!err, "{out}");
    assert!(
        out["diff"].as_str().unwrap().contains("+  replicas: 1"),
        "{out}"
    );
    let (err, out) = mcp.tool(6, "resource.apply", json!({ "context": "kind-dev", "namespace": "kube-system", "manifest": "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: x\n" }));
    assert!(err);
    assert!(out.to_string().contains("protected"), "{out}");
    // A forward asks the user: nobody watches here, so it is refused.
    let (err, out) = mcp.tool(
        7,
        "port.forward",
        json!({ "context": "kind-dev", "name": "api-1" }),
    );
    assert!(err, "{out}");
    assert!(out.to_string().contains("approval"), "{out}");

    // The calls ran in the daemon, as the MCP client.
    assert_eq!(s.json(&["daemon", "status"])["running"], true);
    let audit = wait_for("the audit log", || {
        Some(s.audit()).filter(|a| a.contains("test-client"))
    });
    assert!(audit.contains("resource.get"), "{audit}");
    assert!(
        !audit.contains("hunter2") && !audit.contains("token-"),
        "{audit}"
    );
}

/// An HTTP GET through a local address: the response's text.
fn http_get(address: &str) -> std::io::Result<String> {
    use std::io::Read;
    let mut stream = std::net::TcpStream::connect(address)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.write_all(b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")?;
    let mut text = String::new();
    stream.read_to_string(&mut text)?;
    Ok(text)
}

/// `capstan exec`: the command's output, its exit code, Secret values
/// masked; for an agent it asks every time, and never on prod.
#[test]
fn exec_runs_commands_and_asks_agents_every_time() {
    let s = Sandbox::new();
    let out = s.ok(s
        .capstan()
        .args(["--no-daemon", "exec", "api-1", "--", "echo", "hi", "there"]));
    assert_eq!(text(&out).0, "hi there\n");
    let out = s
        .capstan()
        .args([
            "--no-daemon",
            "exec",
            "deployment/api",
            "--",
            "fail",
            "nope",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{:?}", text(&out));
    assert!(text(&out).1.ends_with("\nnope\n"), "{:?}", text(&out));
    let out = s
        .capstan()
        .args(["--no-daemon", "exec", "api-1", "--", "exit", "7"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7), "{:?}", text(&out));
    let out = s.ok(s
        .capstan()
        .args(["--no-daemon", "exec", "api-1", "--", "env"]));
    let (stdout, stderr) = text(&out);
    assert!(
        stdout.contains("DB_PASSWORD=••••") && !stdout.contains("hunter2"),
        "{stdout}"
    );
    assert!(stderr.contains("masked"), "{stderr}");
    let out = s
        .capstan()
        .args(["--no-daemon", "exec", "-it", "api-1", "--", "sh"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        text(&out).1.contains("kubectl exec -it"),
        "{:?}",
        text(&out)
    );

    // An agent: never on prod; elsewhere it waits for the user, each time.
    let out = s
        .agent()
        .args(["--context", "shop", "exec", "api-1", "--", "ls"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{:?}", text(&out));
    assert!(text(&out).1.contains("capstan exec"), "{:?}", text(&out));
    let mut watcher = s.daemon_and_watcher();
    let agent = s
        .agent()
        .args([
            "--context",
            "kind-dev",
            "exec",
            "api-1",
            "--",
            "sh",
            "-c",
            "mysql --password=hunter2",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pending = s.pending();
    assert_eq!(pending["action"], "pod.exec");
    assert_eq!(pending["context"]["rule"], "builtin:exec");
    assert_eq!(pending["grantable"], false);
    let summary = pending["summary"].as_str().unwrap();
    assert!(
        summary.contains("run a command in pod/api-1") && summary.contains("--password=••••"),
        "{summary}"
    );
    assert!(!pending.to_string().contains("hunter2"), "{pending}");
    let id = pending["approval_id"].as_str().unwrap();
    s.ok(s.capstan().args(["approvals", "allow", id]));
    let out = agent.wait_with_output().unwrap();
    // The fake has no `sh`: the command ran, and failed, in the pod.
    assert_eq!(out.status.code(), Some(1), "{:?}", text(&out));
    assert!(
        text(&out).1.contains("executable file not found"),
        "{:?}",
        text(&out)
    );
    let audit = wait_for("the audit line", || {
        Some(s.audit()).filter(|a| a.contains("pod.exec"))
    });
    assert!(!audit.contains("hunter2"), "{audit}");
    let _ = watcher.kill();
    let _ = watcher.wait();
}

/// `capstan forward` starts the daemon and leaves the forward there: it
/// outlives the command, keeps the daemon from exiting idle, and stops
/// with `capstan forwards stop`.
#[test]
fn a_forward_outlives_the_command_and_keeps_the_daemon() {
    let s = Sandbox::new();
    s.ok(s.capstan().args(["daemon", "start", "--idle-timeout", "1"]));
    let out = s.ok(s.capstan().args(["forward", "deployment/api"]));
    let (stdout, stderr) = text(&out);
    let url = stdout.trim().to_owned();
    assert!(url.starts_with("http://127.0.0.1:"), "{stdout}");
    assert!(
        stderr.contains("→ deployment/api port 8080 (pod api-1 port 8080)"),
        "{stderr}"
    );
    let address = url.trim_start_matches("http://").to_owned();
    let page = http_get(&address).unwrap();
    assert!(page.contains("hello from api-1:8080"), "{page}");

    // The command is gone, the forward isn't, and the idle daemon stays.
    std::thread::sleep(Duration::from_secs(3));
    assert!(
        windlass_daemon::lock_holder(&s.socket).is_some(),
        "the daemon exited"
    );
    assert!(http_get(&address).unwrap().contains("hello from api-1"));
    let list = s.json(&["forwards"]);
    let forward = &list["forwards"][0];
    assert_eq!(
        (forward["target"].as_str(), forward["connections"].as_u64()),
        (Some("deployment/api"), Some(2)),
        "{list}"
    );
    let out = s.ok(s.capstan().args(["forwards"]));
    assert!(
        text(&out).0.contains("deployment/api:8080"),
        "{:?}",
        text(&out)
    );

    // Asked again: the same one.
    let again = s.json(&["forward", "deployment/api", "8080"]);
    assert_eq!(
        (again["id"].clone(), again["reused"].clone()),
        (forward["id"].clone(), json!(true))
    );

    let id = forward["id"].as_str().unwrap();
    let out = s.ok(s.capstan().args(["forwards", "stop", id]));
    assert_eq!(
        text(&out).0,
        format!("stopped {id} (deployment/api:8080)\n")
    );
    assert!(http_get(&address).is_err());
    // Nothing keeps it now: the daemon exits idle.
    wait_for("the idle daemon to exit", || {
        windlass_daemon::lock_holder(&s.socket)
            .is_none()
            .then_some(())
    });
}

/// `capstan help agents`: the guide; `help COMMAND`: its help.
#[test]
fn help_agents_prints_the_guide() {
    let s = Sandbox::new();
    let out = s.ok(s.capstan().args(["help", "agents"]));
    let guide = text(&out).0;
    assert!(
        guide.starts_with("# capstan: Kubernetes for coding agents"),
        "{guide}"
    );
    assert!(
        guide.contains("--dry-run") && guide.contains("PROD"),
        "{guide}"
    );
    let out = s.ok(s.capstan().args(["help", "forward"]));
    assert!(text(&out).0.contains("[LOCAL:]PORT"), "{:?}", text(&out));
    let out = s.ok(s.capstan().arg("--help"));
    assert!(
        text(&out).0.contains("capstan help agents"),
        "{:?}",
        text(&out)
    );
}
