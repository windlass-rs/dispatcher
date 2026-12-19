//! The app mesh end to end: two test apps (`windlass-mesh-test-app` as
//! `alpha` and `beta`), each with its own daemon, found through their
//! discovery entries; one approvals inbox (`windlass approvals`); one MCP
//! entry (`windlass mcp`); and a typed cross-app call.
//!
//! Every process gets a temp `HOME` and `WINDLASS_HOME`, no `XDG_*` and no
//! coding-agent variables (unless a test sets one on purpose), and every
//! daemon is stopped (or killed) before the test ends.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation};
use rmcp::transport::TokioChildProcess;
use serde_json::{Value, json};
use windlass_cli::agent::HARNESS_VARS;
use windlass_mesh::test_app::{AddInput, ItemAdd, ItemList, ListInput, ListOutput};
use windlass_protocol::mesh::{self, AppEntry};
use windlass_protocol::{ClientInfo, ClientKind};

const APP_BIN: &str = env!("CARGO_BIN_EXE_windlass-mesh-test-app");
const WINDLASS_BIN: &str = env!("CARGO_BIN_EXE_windlass");

/// A temp home, a temp windlass home, and the daemons started in them.
struct Mesh {
    dir: tempfile::TempDir,
    daemons: Vec<(String, Child)>,
}

impl Mesh {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("home")).unwrap();
        Self {
            dir,
            daemons: Vec::new(),
        }
    }

    fn windlass_home(&self) -> PathBuf {
        self.dir.path().join("windlass")
    }

    fn apps_dir(&self) -> PathBuf {
        self.windlass_home().join(mesh::APPS_DIR)
    }

    fn socket(&self, app: &str) -> PathBuf {
        self.dir.path().join(format!("{app}.sock"))
    }

    /// A command with the isolated environment.
    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.env("HOME", self.dir.path().join("home"))
            .env(mesh::HOME_ENV, self.windlass_home())
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("DISPATCHER_CALLER")
            // `$CI` makes an app's CLI run in-process instead of in its daemon.
            .env_remove("CI")
            // Approvals raised before a watcher connects wait instead of
            // being denied after 5 s (debug builds only).
            .env("ALPHA_TEST_NO_RESPONDER_MS", "60000")
            .env("BETA_TEST_NO_RESPONDER_MS", "60000")
            .stdin(Stdio::null());
        for var in HARNESS_VARS {
            cmd.env_remove(var);
        }
        cmd
    }

    /// The test app `app` (its CLI).
    fn app(&self, app: &str) -> Command {
        let mut cmd = self.command(APP_BIN);
        cmd.env(windlass_mesh::test_app::NAME_ENV, app)
            .arg("--socket")
            .arg(self.socket(app));
        cmd
    }

    fn windlass(&self) -> Command {
        self.command(WINDLASS_BIN)
    }

    /// Starts `app`'s daemon in the foreground and waits for its entry.
    fn start(&mut self, app: &str) -> AppEntry {
        self.start_with(app, &[])
    }

    /// [`start`](Self::start) with extra variables (`ALPHA_TRUST`, ...).
    fn start_with(&mut self, app: &str, env: &[(&str, &str)]) -> AppEntry {
        let child = self
            .app(app)
            .envs(env.iter().copied())
            .args(["daemon", "run", "--idle-timeout", "never"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        self.daemons.push((app.to_owned(), child));
        let apps = self.apps_dir();
        wait_for(&format!("{app}'s discovery entry"), || {
            mesh::find_in(&apps, app)
        })
    }

    /// Stops `app`'s daemon cleanly (`daemon stop`) and reaps it.
    fn stop(&mut self, app: &str) {
        let out = self.app(app).args(["daemon", "stop"]).output().unwrap();
        assert!(out.status.success(), "{}", text(&out));
        let at = self.daemons.iter().position(|(n, _)| n == app).unwrap();
        let (_, mut child) = self.daemons.remove(at);
        child.wait().unwrap();
    }

    /// Kills `app`'s daemon (SIGKILL): it leaves its entry behind.
    fn kill(&mut self, app: &str) {
        let at = self.daemons.iter().position(|(n, _)| n == app).unwrap();
        let (_, mut child) = self.daemons.remove(at);
        child.kill().unwrap();
        child.wait().unwrap();
    }
}

impl Drop for Mesh {
    fn drop(&mut self) {
        for (_, child) in &mut self.daemons {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn wait_for<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn text(out: &Output) -> String {
    format!(
        "status {}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn json_out(out: &Output) -> Value {
    assert!(out.status.success(), "{}", text(out));
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(out)))
}

/// `windlass approvals list --json`'s approvals.
fn pending(mesh: &Mesh) -> Vec<Value> {
    let out = mesh
        .windlass()
        .args(["approvals", "list", "--json"])
        .output()
        .unwrap();
    json_out(&out)["approvals"].as_array().unwrap().clone()
}

#[test]
fn daemons_advertise_themselves_and_stale_entries_are_dropped() {
    let mut mesh = Mesh::new();
    let alpha = mesh.start("alpha");
    let beta = mesh.start("beta");

    assert_eq!(alpha.format, mesh::ENTRY_FORMAT);
    assert_eq!(alpha.display_name, "Alpha");
    assert_eq!(alpha.version, "0.0.1");
    assert_eq!(alpha.protocol_version, windlass_protocol::PROTOCOL_VERSION);
    assert_eq!(alpha.socket, mesh.socket("alpha"));
    let mcp = alpha.mcp.clone().unwrap();
    assert_eq!(
        mcp[1..],
        [
            "--socket".to_owned(),
            mesh.socket("alpha").display().to_string(),
            "mcp".to_owned()
        ]
    );
    assert_ne!(alpha.pid, beta.pid);

    // `windlass apps` lists both.
    let out = mesh.windlass().args(["apps", "--json"]).output().unwrap();
    let names: Vec<String> = json_out(&out)["apps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["alpha", "beta"]);

    // A clean exit removes the entry.
    mesh.stop("alpha");
    assert!(!mesh::entry_path(&mesh.apps_dir(), "alpha").exists());

    // A killed daemon leaves it behind; readers ignore and remove it.
    mesh.kill("beta");
    assert!(mesh::entry_path(&mesh.apps_dir(), "beta").exists());
    assert!(mesh::discover_in(&mesh.apps_dir()).is_empty());
    assert!(!mesh::entry_path(&mesh.apps_dir(), "beta").exists());
}

#[test]
fn a_private_daemon_is_not_advertised_without_windlass_home() {
    let mesh = Mesh::new();
    let mut child = mesh
        .app("alpha")
        .env_remove(mesh::HOME_ENV)
        .args(["daemon", "run", "--idle-timeout", "never"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let socket = mesh.socket("alpha");
    wait_for("the daemon's socket", || socket.exists().then_some(()));
    // Where it would have gone without $WINDLASS_HOME: nowhere under HOME.
    let home = mesh.dir.path().join("home");
    let written = walk(&home)
        .into_iter()
        .any(|p| p.extension().is_some_and(|e| e == "json"));
    let _ = child.kill();
    let _ = child.wait();
    assert!(!written, "a private daemon wrote a discovery entry");
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

#[test]
fn one_inbox_lists_and_answers_every_apps_approvals() {
    let mut mesh = Mesh::new();
    mesh.start("alpha");
    mesh.start("beta");

    // A coding agent (Claude Code) adds an item in each app: each app's
    // policy asks.
    let agent = |app: &str, text: &str| {
        mesh.app(app)
            .env("CLAUDECODE", "1")
            .args(["--daemon", "call", "item.add", "--input"])
            .arg(json!({ "text": text }).to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let alpha_call = agent("alpha", "from claude");
    let beta_call = agent("beta", "from claude");
    let approvals = wait_for("both approvals", || {
        let list = pending(&mesh);
        (list.len() == 2).then_some(list)
    });
    let mut apps: Vec<&str> = approvals
        .iter()
        .map(|a| a["app"].as_str().unwrap())
        .collect();
    apps.sort_unstable();
    assert_eq!(apps, ["alpha", "beta"]);
    for a in &approvals {
        assert_eq!(a["action"], "item.add");
        assert_eq!(
            a["caller"],
            json!({ "kind": "agent_cli", "harness": "claude-code" })
        );
    }
    let id_of = |app: &str| {
        let a = approvals.iter().find(|a| a["app"] == app).unwrap();
        a["approval_id"].as_str().unwrap().to_owned()
    };

    // The text listing labels each by app.
    let out = mesh.windlass().args(["approvals"]).output().unwrap();
    let listing = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        listing.contains(&format!("alpha:{}", id_of("alpha"))),
        "{listing}"
    );
    assert!(
        listing.contains(&format!("beta:{}", id_of("beta"))),
        "{listing}"
    );

    // Allow alpha's by `<app>:<id>`, deny beta's by its bare id, through
    // the app's own `approvals --all-apps`.
    let out = mesh
        .windlass()
        .args(["approvals", "allow"])
        .arg(format!("alpha:{}", id_of("alpha")))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("allowed alpha:"));
    let out = mesh
        .app("alpha")
        .args(["approvals", "--all-apps", "deny"])
        .arg(id_of("beta"))
        .args(["--reason", "not now"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .contains("(item.add by agent-cli:claude-code, in Beta)")
    );

    let alpha_out = alpha_call.wait_with_output().unwrap();
    assert!(alpha_out.status.success(), "{}", text(&alpha_out));
    assert_eq!(json_out(&alpha_out), json!({ "count": 1 }));
    let beta_out = beta_call.wait_with_output().unwrap();
    assert!(!beta_out.status.success(), "{}", text(&beta_out));
    assert!(
        String::from_utf8_lossy(&beta_out.stderr).contains("not now"),
        "{}",
        text(&beta_out)
    );
    assert!(pending(&mesh).is_empty());

    // An agent may not answer.
    let out = mesh
        .windlass()
        .env("CLAUDECODE", "1")
        .args(["approvals", "list"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("for the user only"));

    mesh.stop("alpha");
    mesh.stop("beta");
    let out = mesh.windlass().args(["approvals"]).output().unwrap();
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
}

#[tokio::test(flavor = "multi_thread")]
async fn one_mcp_entry_offers_every_apps_tools() {
    let mut mesh = Mesh::new();
    mesh.start("alpha");
    mesh.start("beta");

    let mut cmd = mesh.windlass();
    cmd.arg("mcp").stderr(Stdio::null());
    let (transport, _) = TokioChildProcess::builder(tokio::process::Command::from(cmd))
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let client = ClientConfig::new(
        ClientCapabilities::default(),
        // A client claiming an app's name: it runs as `app_beta`, through
        // the proxy and the app's own server alike.
        Implementation::new("app:beta", "1.0"),
    )
    .serve(transport)
    .await
    .unwrap();
    let info = client.peer().peer_info().unwrap();
    assert_eq!(info.server_info.as_ref().unwrap().name, "windlass");
    let instructions = info.instructions.clone().unwrap();
    assert!(
        instructions.contains("## Alpha (`alpha.*`"),
        "{instructions}"
    );
    assert!(instructions.contains("## Beta (`beta.*`"), "{instructions}");
    assert!(
        instructions.contains("item.add asks the user first"),
        "{instructions}"
    );

    let mut names: Vec<String> = client
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.into_owned())
        .collect();
    names.sort();
    // Each app's groups apply: `approval.*` is never offered.
    assert_eq!(
        names,
        [
            "alpha.item.add",
            "alpha.item.list",
            "beta.item.add",
            "beta.item.list"
        ]
    );

    // Add an item in beta as the user (its CLI), then read it over MCP.
    let out = mesh
        .app("beta")
        .args([
            "--daemon",
            "call",
            "item.add",
            "--input",
            r#"{"text":"hello"}"#,
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let result = client
        .peer()
        .call_tool(CallToolRequestParams::new("beta.item.list"))
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{result:?}");
    let body = serde_json::to_string(&result.content).unwrap();
    assert!(body.contains("hello"), "{body}");

    // A write runs through alpha's policy as our MCP client (not as
    // `windlass`): it asks, and a denial comes back as a tool error.
    let peer = client.peer().clone();
    let add = tokio::spawn(async move {
        let mut params = CallToolRequestParams::new("alpha.item.add");
        params.arguments = json!({ "text": "x" }).as_object().cloned();
        peer.call_tool(params).await
    });
    let approval = wait_for("the MCP call's approval", || {
        let list = pending(&mesh);
        (list.len() == 1).then(|| list[0].clone())
    });
    assert_eq!(approval["app"], "alpha");
    assert_eq!(
        approval["caller"],
        json!({ "kind": "mcp", "client": "app_beta" })
    );
    let out = mesh
        .windlass()
        .args(["approvals", "deny"])
        .arg(approval["approval_id"].as_str().unwrap())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let denied = add.await.unwrap().unwrap();
    assert_eq!(denied.is_error, Some(true), "{denied:?}");

    let unknown = client
        .peer()
        .call_tool(CallToolRequestParams::new("gamma.item.list"))
        .await;
    assert!(unknown.is_err());

    client.cancel().await.unwrap();
    mesh.stop("alpha");
    mesh.stop("beta");
}

/// Answers the one pending approval (as `allow` or `deny`) once it shows
/// up, after checking its app and caller.
fn answer_one(mesh: &Mesh, app: &str, caller: &Value, verb: &str) {
    let approval = wait_for(&format!("an approval in {app}"), || {
        let list = pending(mesh);
        (list.len() == 1).then(|| list[0].clone())
    });
    assert_eq!(approval["app"], app);
    assert_eq!(&approval["caller"], caller);
    let id = format!("{app}:{}", approval["approval_id"].as_str().unwrap());
    let out = mesh
        .windlass()
        .args(["approvals", verb, &id])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
}

#[tokio::test(flavor = "multi_thread")]
async fn another_app_calls_through_the_callees_policy() {
    let mut mesh = Mesh::new();
    // alpha trusts app beta (a rule `mcp:app:beta`); beta trusts nobody.
    let alpha = mesh.start_with("alpha", &[("ALPHA_TRUST", "mcp:app:beta")]);
    mesh.start("beta");

    // A real mesh call: beta's daemon adds an item in alpha, typed
    // (`mesh::connect` + `Client::call::<ItemAdd>`), as `app:beta`, which
    // alpha's rule allows without asking.
    let relay = |from: &str, to: &str| {
        mesh.app(from)
            .args(["--daemon", "--json", "call", "item.relay", "--input"])
            .arg(json!({ "app": to, "text": format!("from {from}") }).to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let out = relay("beta", "alpha").wait_with_output().unwrap();
    assert_eq!(json_out(&out), json!({ "count": 1 }));
    assert!(pending(&mesh).is_empty());

    // alpha calling beta: beta's policy asks, with alpha as the caller.
    let call = relay("alpha", "beta");
    answer_one(
        &mesh,
        "beta",
        &json!({ "kind": "mcp", "client": "app:alpha" }),
        "allow",
    );
    assert_eq!(
        json_out(&call.wait_with_output().unwrap()),
        json!({ "count": 1 })
    );

    // Forgeries. Any other process claiming to be beta is refused at the
    // handshake: it isn't the daemon beta's entry names.
    let err = mesh::connect_entry(&alpha, ClientInfo::new("beta", ClientKind::App, "0.0.1"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("is not its daemon"), "{err}");
    // An MCP-kind connection named like the app runs as `app_beta`: alpha's
    // `mcp:app:beta` rule doesn't apply, so the write asks.
    let (client, init) = mesh::connect_entry(
        &alpha,
        ClientInfo::new("app:beta", ClientKind::Mcp, "0.0.1"),
    )
    .await
    .unwrap();
    assert_eq!(init.server.name, "alpha");
    assert_eq!(init.protocol_version, windlass_protocol::PROTOCOL_VERSION);
    let list: ListOutput = client.call::<ItemList>(ListInput {}).await.unwrap();
    assert_eq!(list.items, ["from beta"]);
    let add = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .call::<ItemAdd>(AddInput {
                    text: "forged".into(),
                })
                .await
        }
    });
    answer_one(
        &mesh,
        "alpha",
        &json!({ "kind": "mcp", "client": "app_beta" }),
        "deny",
    );
    assert!(add.await.unwrap().is_err());
    drop(client);

    // The same over alpha's own MCP server (stdio).
    let mut cmd = mesh.app("alpha");
    cmd.arg("mcp").stderr(Stdio::null());
    let (transport, _) = TokioChildProcess::builder(tokio::process::Command::from(cmd))
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mcp = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("app:beta", "1.0"),
    )
    .serve(transport)
    .await
    .unwrap();
    let peer = mcp.peer().clone();
    let add = tokio::spawn(async move {
        let mut params = CallToolRequestParams::new("item.add");
        params.arguments = json!({ "text": "forged" }).as_object().cloned();
        peer.call_tool(params).await
    });
    answer_one(
        &mesh,
        "alpha",
        &json!({ "kind": "mcp", "client": "app_beta" }),
        "deny",
    );
    assert_eq!(add.await.unwrap().unwrap().is_error, Some(true));
    mcp.cancel().await.unwrap();

    // A wrong app on the entry's socket is refused.
    let mut wrong = alpha.clone();
    wrong.name = "gamma".into();
    let err = mesh::connect_entry(&wrong, ClientInfo::new("beta", ClientKind::Mcp, "0.0.1"))
        .await
        .unwrap_err();
    assert!(matches!(err, mesh::MeshError::WrongApp { .. }), "{err}");

    mesh.stop("alpha");
    mesh.stop("beta");
}
