//! Dispatcher reaching a cluster service through Capstan over the app mesh
//! (ARCHITECTURE.md §5 "Forwards", §2b "App mesh"): a real Dispatcher daemon
//! (`dispatch daemon start`) and a Capstan daemon served in this process
//! (Capstan's registry on its own socket, advertised in the same temp
//! windlass home) on capstan-core's fake Kubernetes API, whose port forward
//! to the Service's pod reaches a wiremock server. Every process gets a
//! temp `HOME`, `WINDLASS_HOME` and socket, no `XDG_*` from the user and no
//! agent variables unless the test sets one; the daemon is stopped at the
//! end, and Capstan's forwards with it.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use capstan_core::fake::FakeApi;
use capstan_core::{ApprovalBroker, CAPSTAN, Clusters, ConfigStore, Options, Registry};
use serde_json::{Value, json};
use tempfile::TempDir;
use windlass_core::action::{Caller, CancellationToken, Invocation};
use windlass_protocol::mesh::{self, AppEntry};
use windlass_protocol::{Backend, RegistryBackend, ServerConfig, serve_with_config};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "cluster-test-token-0123456789";
const DEV_API: &str = "capstan://kind-dev/shop/service/api:8080";
const PROD_API: &str = "capstan://eks-production/shop/service/api:8080";

/// The sample rule ARCHITECTURE.md §2b documents: Dispatcher may open
/// forwards on non-prod contexts without asking.
const TRUST_DISPATCHER: &str = r#"
[[rule]]
id = "dispatcher-forwards"
caller = "mcp:app:dispatcher"
action = "port.forward"
prod = false
decision = "allow"
note = "Dispatcher may forward to non-prod services"
"#;

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// Capstan, served from this process.
struct Capstan {
    registry: Arc<Registry>,
    shutdown: CancellationToken,
    _entry: mesh::Registration,
}

impl Capstan {
    fn user() -> Caller {
        Caller::Cli {
            client: "test".into(),
        }
    }

    fn call(&self, rt: &tokio::runtime::Runtime, action: &str, input: Value) -> Value {
        rt.block_on(
            self.registry
                .invoke(Invocation::new(action, input, Self::user())),
        )
        .unwrap()
    }

    fn pending(&self, rt: &tokio::runtime::Runtime) -> Vec<Value> {
        let out = self.call(rt, "approval.list", json!({}));
        out["approvals"].as_array().cloned().unwrap_or_default()
    }

    /// Waits for the one approval Capstan raises while `child` runs, and
    /// answers it.
    fn answer(&self, rt: &tokio::runtime::Runtime, child: &mut Child, decision: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if child.try_wait().unwrap().is_some() {
                let mut out = String::new();
                if let Some(mut stdout) = child.stdout.take() {
                    let _ = stdout.read_to_string(&mut out);
                }
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut out);
                }
                panic!("the send ended before Capstan asked anything: {out}");
            }
            if let [one] = self.pending(rt).as_slice() {
                self.call(
                    rt,
                    "approval.respond",
                    json!({ "approval_id": one["approval_id"], "decision": decision }),
                );
                return one.clone();
            }
            assert!(
                Instant::now() < deadline,
                "Capstan raised no approval: {:?}",
                self.pending(rt)
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

struct Sandbox {
    dir: TempDir,
    runtime: tokio::runtime::Runtime,
    server: MockServer,
    fake: FakeApi,
    capstan: Option<Capstan>,
}

impl Sandbox {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        copy_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/basic"),
            &dir.path().join("ws"),
        );
        std::fs::create_dir_all(dir.path().join("home")).unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        // The service behind the forward: answers only with the token.
        let server = runtime.block_on(MockServer::start());
        runtime.block_on(
            Mock::given(method("GET"))
                .and(path("/users"))
                .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
                .respond_with(ResponseTemplate::new(200).set_body_string("[\"ada\"]"))
                .mount(&server),
        );
        // The cluster: Service shop/api → pod api-1:8080, routed to wiremock.
        let fake = FakeApi::start();
        fake.put(json!({ "apiVersion": "v1", "kind": "Namespace", "metadata": { "name": "shop" }, "status": { "phase": "Active" } }));
        fake.put(json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": { "name": "api-1", "namespace": "shop", "labels": { "app": "api" } },
            "spec": { "containers": [{ "name": "api", "image": "api:1",
                "ports": [{ "name": "http", "containerPort": 8080 }] }] },
            "status": { "phase": "Running", "conditions": [{ "type": "Ready", "status": "True" }] },
        }));
        fake.put(json!({
            "apiVersion": "v1", "kind": "Service",
            "metadata": { "name": "api", "namespace": "shop" },
            "spec": { "selector": { "app": "api" }, "ports": [{ "port": 8080, "targetPort": "http" }] },
        }));
        fake.route("api-1", 8080, *server.address());

        let sb = Self {
            dir,
            runtime,
            server,
            fake,
            capstan: None,
        };
        // dev and prod reach the same service in two clusters.
        let forward = |context: &str| {
            let secrets = if context == "kind-dev" {
                ""
            } else {
                "\n[secrets]\ntoken = {}\n"
            };
            format!(
                "{secrets}\n[forwards]\napi = {{ capstan = \"svc/api\", context = \"{context}\", namespace = \"shop\", port = 8080 }}\n"
            )
        };
        for (env, context) in [("dev", "kind-dev"), ("prod", "eks-production")] {
            let file = sb.ws().join(format!("environments/{env}.toml"));
            let mut text = std::fs::read_to_string(&file).unwrap();
            text.push_str(&forward(context));
            std::fs::write(&file, text).unwrap();
        }
        std::fs::create_dir_all(sb.ws().join("requests/cluster")).unwrap();
        std::fs::write(
            sb.ws().join("requests/cluster/users.toml"),
            "name = \"Cluster users\"\nmethod = \"GET\"\nurl = \"{{api}}/users\"\n\n\
             [[headers]]\nname = \"Authorization\"\nvalue = \"Bearer {{token}}\"\n",
        )
        .unwrap();
        sb
    }

    fn ws(&self) -> PathBuf {
        self.dir.path().join("ws")
    }

    fn windlass_home(&self) -> PathBuf {
        self.dir.path().join("windlass")
    }

    fn apps(&self) -> PathBuf {
        self.windlass_home().join(mesh::APPS_DIR)
    }

    fn capstan_policy(&self) -> PathBuf {
        self.dir.path().join("capstan-policy.toml")
    }

    /// Starts Capstan's daemon (in this process) on the fake API.
    fn start_capstan(&mut self) {
        let kubeconfig = self.dir.path().join("kubeconfig");
        std::fs::write(
            &kubeconfig,
            self.fake
                .kubeconfig(&[("kind-dev", "dev-user"), ("eks-production", "ops")]),
        )
        .unwrap();
        let config = self.dir.path().join("capstan.toml");
        std::fs::write(&config, "# the test's\n").unwrap();
        let registry = capstan_core::registry(Options {
            clusters: Arc::new(Clusters::at(vec![kubeconfig])),
            config: ConfigStore::new(Some(config)),
            policy_file: Some(self.capstan_policy()),
            audit: None,
            broker: ApprovalBroker::interactive(),
        })
        .unwrap();
        let socket = self.dir.path().join("capstan.sock");
        let shutdown = CancellationToken::new();
        {
            let _guard = self.runtime.enter();
            let listener = tokio::net::UnixListener::bind(&socket).unwrap();
            let backend: Arc<dyn Backend<Event = windlass_core::events::Event>> =
                Arc::new(RegistryBackend::tokio(Arc::clone(&registry)));
            let config = ServerConfig {
                mesh_dir: Some(self.apps()),
                ..ServerConfig::new(&CAPSTAN)
            };
            self.runtime.spawn(serve_with_config(
                listener,
                backend,
                shutdown.clone(),
                config,
            ));
        }
        let entry = mesh::register_in(&self.apps(), &AppEntry::new(&CAPSTAN, &socket)).unwrap();
        self.capstan = Some(Capstan {
            registry,
            shutdown,
            _entry: entry,
        });
    }

    fn capstan(&self) -> &Capstan {
        self.capstan.as_ref().unwrap()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin("dispatch"));
        for var in dispatcher_cli::agent_caller::DETECTION_VARS {
            cmd.env_remove(var);
        }
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("DISPATCHER_SECRET_") {
                cmd.env_remove(key);
            }
        }
        cmd.current_dir(self.ws())
            .env_remove("DISPATCHER_SOCKET")
            .env_remove("RUST_LOG")
            .env_remove("CI")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_RUNTIME_DIR")
            .env("HOME", self.dir.path().join("home"))
            .env("XDG_CONFIG_HOME", self.dir.path().join("home/.config"))
            .env("XDG_STATE_HOME", self.dir.path().join("home/.state"))
            .env(mesh::HOME_ENV, self.windlass_home())
            .env("PATH", "")
            .env("NO_COLOR", "1")
            .env("DISPATCHER_SECRETS", "env")
            .env("DISPATCHER_POLICY", self.dir.path().join("policy.toml"))
            .env("DISPATCHER_MCP_CONFIG", self.dir.path().join("mcp.toml"))
            .env("DISPATCHER_SECRET_TOKEN", TOKEN)
            .arg("--socket")
            .arg(self.dir.path().join("d.sock"))
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// `dispatch run cluster/users --env <env> --json`, as the user or
    /// (`agent`) as Claude Code's shell tool runs it, started.
    fn send(&self, env: &str, agent: bool) -> Child {
        let mut cmd = self.command(&[
            "run",
            "cluster/users",
            "--env",
            env,
            "--json",
            "--show-body",
        ]);
        if agent {
            cmd.env("CLAUDECODE", "1");
        }
        cmd.spawn().unwrap()
    }

    fn requests(&self) -> usize {
        self.runtime
            .block_on(self.server.received_requests())
            .unwrap_or_default()
            .len()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = self.command(&["daemon", "stop"]).output();
        if let Some(capstan) = self.capstan.take() {
            let _ = capstan
                .registry
                .invoke(Invocation::new(
                    "port.stop",
                    json!({ "all": true }),
                    Capstan::user(),
                ))
                .now_or_never();
            capstan.shutdown.cancel();
        }
    }
}

use futures::FutureExt as _;

fn finish(child: Child) -> (Output, Value) {
    let out = child.wait_with_output().unwrap();
    // `run --json`: one result; its `error` when it failed.
    let json: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    let result = json["results"][0].clone();
    let result = match result.get("error") {
        Some(error) => error.clone(),
        None => result,
    };
    (out, result)
}

fn text(out: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn sends_reach_cluster_services_through_capstan_under_both_policies() {
    let mut sb = Sandbox::new();
    let out = sb.command(&["daemon", "start"]).output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let deadline = Instant::now() + Duration::from_secs(15);
    while mesh::find_in(&sb.apps(), "dispatcher").is_none() {
        assert!(
            Instant::now() < deadline,
            "Dispatcher's daemon never joined the mesh"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    // Capstan isn't running: the send says how to start it.
    let (out, err) = finish(sb.send("dev", false));
    assert!(!out.status.success(), "{}", text(&out));
    let message = err["message"].as_str().unwrap_or_default().to_owned();
    assert!(
        message.contains("needs Capstan, which isn't running")
            && message.contains("capstan daemon start"),
        "{}",
        text(&out)
    );
    assert_eq!(err["details"]["mesh"]["state"], "not_running", "{err}");

    sb.start_capstan();
    let rt = &sb.runtime;

    // The user's send: Capstan asks about the forward, as it would for any
    // agent, naming Dispatcher as the caller.
    let mut child = sb.send("dev", false);

    let asked = sb.capstan().answer(rt, &mut child, "allow_once");
    assert_eq!(
        asked["caller"],
        json!({ "kind": "mcp", "client": "app:dispatcher" })
    );
    assert_eq!(asked["action"], "port.forward");
    let summary = asked["summary"].as_str().unwrap();
    assert!(
        summary.contains("forward a local port to service/api in namespace shop on kind-dev"),
        "{summary}"
    );
    let (out, sent) = finish(child);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(sent["status"], 200, "{sent}");
    assert_eq!(sent["body"], "[\"ada\"]", "{sent}");
    assert_eq!(sent["forward"]["service"], DEV_API, "{sent}");
    let address = sent["forward"]["address"].as_str().unwrap().to_owned();
    assert!(address.starts_with("127.0.0.1:"), "{sent}");
    assert_eq!(sb.requests(), 1);
    assert!(!text(&out).contains(TOKEN));

    // The token is bound to the service, not to the forward's port.
    let out = sb
        .command(&["secret", "hosts", "token", "--env", "dev", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let hosts = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(hosts.contains(DEV_API), "{hosts}");
    assert!(!hosts.contains(&address), "{hosts}");

    // Claude Code's send of the same request: Dispatcher allows it (a read
    // in dev, the token bound to this service), but the forward the user
    // opened is no shortcut: Capstan is asked again, and says no.
    let mut child = sb.send("dev", true);
    let asked = sb.capstan().answer(rt, &mut child, "deny");
    assert_eq!(asked["caller"]["client"], "app:dispatcher");
    let (out, err) = finish(child);
    assert!(!out.status.success(), "{}", text(&out));
    assert_eq!(err["code"], "denied", "{err}");
    assert!(
        err["message"].as_str().unwrap().contains("Capstan"),
        "{err}"
    );
    assert_eq!(sb.requests(), 1);

    // The user trusts Dispatcher's forwards on non-prod contexts: the
    // agent's send goes through the running forward without a prompt.
    std::fs::write(sb.capstan_policy(), TRUST_DISPATCHER).unwrap();
    let (out, sent) = finish(sb.send("dev", true));
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(sent["forward"]["address"], address.as_str(), "{sent}");
    assert_eq!(sb.requests(), 2);
    assert!(sb.capstan().pending(rt).is_empty());

    // A prod context still asks, every time, rule or not (and its forward
    // is a new one, in another cluster).
    let mut child = sb.send("prod", false);
    let asked = sb.capstan().answer(rt, &mut child, "allow_session");
    let summary = asked["summary"].as_str().unwrap();
    assert!(summary.contains("on eks-production (PROD"), "{summary}");
    assert_eq!(asked["grantable"], false, "{asked}");
    let (out, sent) = finish(child);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(sent["forward"]["service"], PROD_API, "{sent}");
    assert_eq!(sent["forward"]["prod"], true, "{sent}");
    assert_eq!(sb.requests(), 3);

    // Capstan's view: both forwards, started by Dispatcher.
    let list = sb.capstan().call(rt, "port.list", json!({}));
    let forwards = list["forwards"].as_array().unwrap();
    assert_eq!(forwards.len(), 2, "{list}");
    assert!(forwards.iter().all(|f| f["started_by"] != "you"), "{list}");
}

#[test]
fn an_embedded_dispatcher_calls_capstan_as_an_untrusted_client() {
    let mut sb = Sandbox::new();
    sb.start_capstan();
    std::fs::write(sb.capstan_policy(), TRUST_DISPATCHER).unwrap();
    // No daemon: the CLI's own host isn't Dispatcher's advertised daemon,
    // so Capstan sees `other:dispatcher`, which the trust rule doesn't
    // name: it asks.
    let mut child = sb
        .command(&["--no-daemon", "run", "cluster/users", "--json"])
        .spawn()
        .unwrap();
    let asked = sb.capstan().answer(&sb.runtime, &mut child, "allow_once");
    assert_eq!(
        asked["caller"],
        json!({ "kind": "mcp", "client": "other:dispatcher" })
    );
    let (out, sent) = finish(child);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(sent["forward"]["service"], DEV_API, "{sent}");
}
