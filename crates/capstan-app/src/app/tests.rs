//! App tests against an embedded registry on capstan-core's fake
//! Kubernetes API (feature `fake-api`): a temp kubeconfig and capstan.toml,
//! no policy file or audit log, no daemon, no keychain (Capstan keeps no
//! secrets of its own). The registry is built here from explicit paths
//! (`Clusters::at`, `ConfigStore::new`), so nothing reads `HOME`,
//! `KUBECONFIG`, `XDG_*`, `CAPSTAN_*` or the agent-detection variables, and
//! the window remembers nothing (no app config).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{sync::Arc, time::Duration};

use capstan_core::{ApprovalBroker, Clusters, ConfigStore, Options, fake::FakeApi};
use gpui::{TestAppContext, VisualTestContext};
use serde_json::{Value, json};
use windlass_core::action::{ApprovalDecision, Caller, Invocation};
use windlass_protocol::RegistryBackend;
use windlass_ui::approvals::ApprovalPresenter as _;

use super::*;
use crate::{api::CapstanBackend, approvals::CapstanPresenter, model::Badge};

const DB_PASSWORD_B64: &str = "aHVudGVyMg==";

struct Cluster {
    fake: FakeApi,
    _dir: tempfile::TempDir,
    kubeconfig: std::path::PathBuf,
    config: std::path::PathBuf,
}

/// Three contexts on one fake API: `kind-dev` (the kubeconfig's current,
/// not prod), `shop` (tagged prod in capstan.toml) and `eks-production`
/// (prod by its name), and a few objects in `default`.
fn cluster() -> Cluster {
    let fake = FakeApi::start();
    let dir = tempfile::tempdir().unwrap();
    let kubeconfig = dir.path().join("kubeconfig");
    std::fs::write(
        &kubeconfig,
        fake.kubeconfig(&[
            ("kind-dev", "dev-user"),
            ("shop", "shop-user"),
            ("eks-production", "ops"),
        ]),
    )
    .unwrap();
    let config = dir.path().join("capstan.toml");
    std::fs::write(
        &config,
        format!(
            "[contexts.shop]\nserver = \"{}\"\nuser = \"shop-user\"\ntags = [\"prod\"]\n",
            fake.url()
        ),
    )
    .unwrap();
    for ns in ["default", "kube-system"] {
        fake.put(json!({ "apiVersion": "v1", "kind": "Namespace", "metadata": { "name": ns }, "status": { "phase": "Active" } }));
    }
    fake.put(json!({
        "apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": { "name": "api", "namespace": "default", "uid": "deploy-uid",
            "annotations": { "deployment.kubernetes.io/revision": "2" } },
        "spec": { "replicas": 3, "selector": { "matchLabels": { "app": "api" } },
            "template": { "metadata": { "labels": { "app": "api" } },
                "spec": { "containers": [{ "name": "api", "image": "api:1.1" }] } } },
        "status": { "replicas": 3, "readyReplicas": 3, "updatedReplicas": 3, "availableReplicas": 3 },
    }));
    fake.put(json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": { "name": "api-2-a", "namespace": "default", "labels": { "app": "api" } },
        "spec": { "containers": [{ "name": "api", "image": "api:1.1" }], "nodeName": "node-1" },
        "status": { "phase": "Running", "containerStatuses": [{ "ready": true, "restartCount": 0 }] },
    }));
    fake.set_logs("default", "api-2-a", "api starting\napi ready\n", None);
    fake.put(json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": { "name": "web-1", "namespace": "default", "labels": { "app": "web" } },
        "spec": { "containers": [{ "name": "web", "image": "web:1",
            "ports": [{ "name": "http", "containerPort": 8080 }] }] },
        "status": { "phase": "Running", "conditions": [{ "type": "Ready", "status": "True" }] },
    }));
    fake.put(json!({
        "apiVersion": "v1", "kind": "Service",
        "metadata": { "name": "web", "namespace": "default" },
        "spec": { "selector": { "app": "web" }, "ports": [{ "port": 80, "targetPort": "http" }] },
    }));
    fake.put(json!({
        "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": { "name": "db", "namespace": "default" },
        "data": { "password": DB_PASSWORD_B64 },
    }));
    fake.put(json!({
        "apiVersion": "v1", "kind": "ConfigMap",
        "metadata": { "name": "cfg", "namespace": "default" },
        "data": { "mode": "fast" },
    }));
    Cluster {
        fake,
        _dir: dir,
        kubeconfig,
        config,
    }
}

fn api(cluster: &Cluster) -> Api {
    let (kubeconfig, config) = (cluster.kubeconfig.clone(), cluster.config.clone());
    crate::api::with_backend("test", move || {
        let registry = capstan_core::registry(Options {
            clusters: Arc::new(Clusters::at(vec![kubeconfig])),
            config: ConfigStore::new(Some(config)),
            policy_file: None,
            audit: None,
            // The window answers approvals, as the daemon's broker would.
            broker: ApprovalBroker::interactive(),
        })
        .map_err(|e| e.to_string())?;
        let backend: Arc<CapstanBackend> =
            Arc::new(RegistryBackend::try_tokio(registry).map_err(|e| e.to_string())?);
        Ok(backend)
    })
    .unwrap()
}

/// Runs the GPUI executor until `done` holds; actions run on the API's
/// tokio threads, so this also waits in real time.
fn wait_until(cx: &mut VisualTestContext, mut done: impl FnMut(&mut VisualTestContext) -> bool) {
    for _ in 0..1000 {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for the backend");
}

struct Harness<'a> {
    cluster: Cluster,
    api: Api,
    app: Entity<CapstanApp>,
    cx: &'a mut VisualTestContext,
}

fn open(cx: &mut TestAppContext) -> Harness<'_> {
    cx.executor().allow_parking();
    cx.update(init);
    let cluster = cluster();
    let api = api(&cluster);
    let window_api = api.clone();
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let app_slot = slot.clone();
    let (_root, cx) = cx.add_window_view(move |window, cx| {
        let app = cx.new(|cx| CapstanApp::new(window_api, None, window, cx));
        *app_slot.borrow_mut() = Some(app.clone());
        ui::Root::new(app, window, cx)
    });
    let app: Entity<CapstanApp> = slot.borrow_mut().take().unwrap();
    // The contexts load, the kubeconfig's current is picked, its pods list.
    wait_until(cx, |cx| app.read_with(cx, |app, _| app.table.is_some()));
    Harness {
        cluster,
        api,
        app,
        cx,
    }
}

impl Harness<'_> {
    fn read<R>(&mut self, f: impl FnOnce(&CapstanApp, &App) -> R) -> R {
        self.app.read_with(self.cx, f)
    }

    fn wait(&mut self, mut done: impl FnMut(&CapstanApp) -> bool) {
        let app = self.app.clone();
        wait_until(self.cx, |cx| app.read_with(cx, |app, _| done(app)));
    }

    /// Shows `kind` (`Secret`) and waits for its table.
    fn show_kind(&mut self, kind: &str) {
        let ix = KINDS.iter().position(|k| k.kind == kind).unwrap();
        self.app.update(self.cx, |app, cx| app.set_kind(ix, cx));
        self.wait(|app| app.table.as_ref().is_some_and(|t| t.kind == kind) && !app.table_loading);
    }

    /// Picks the row named `name` (as a click on it does) and waits for
    /// the object's detail.
    fn pick(&mut self, name: &str) {
        let row = self.read(|app, _| {
            let table = app.table.as_ref().unwrap();
            let col = table.columns.iter().position(|c| c == "NAME").unwrap();
            table.rows.iter().position(|r| r[col] == name).unwrap()
        });
        self.app.update(self.cx, |app, cx| app.pick_row(row, cx));
        self.wait(|app| {
            app.picked.as_ref().is_some_and(|p| p.name == name)
                && !app.detail.loading
                && app.detail.object.is_some()
        });
    }

    /// The list's `title` column, as drawn (in the rows' order).
    fn column(&mut self, title: &str) -> Vec<String> {
        let title = title.to_owned();
        self.read(move |app, cx| list_column(app, cx, &title))
    }

    fn grid_names(&mut self) -> Vec<String> {
        self.column("Name")
    }
}

fn list_column(app: &CapstanApp, cx: &App, title: &str) -> Vec<String> {
    let list = app.objects.read(cx);
    let col = list
        .columns()
        .iter()
        .position(|c| c.title() == title)
        .unwrap();
    list.rows()
        .iter()
        .map(|r| {
            r.cell(col)
                .map(|c| c.text().to_string())
                .unwrap_or_default()
        })
        .collect()
}

#[gpui::test]
fn the_context_list_shows_the_prod_badge(cx: &mut TestAppContext) {
    let mut h = open(cx);
    let badges: Vec<(String, Badge)> = h.read(|app, _| {
        app.list
            .as_ref()
            .unwrap()
            .contexts
            .iter()
            .map(|c| (c.name.clone(), Badge::of(c)))
            .collect()
    });
    assert_eq!(
        badges,
        [
            ("kind-dev".to_owned(), Badge::None),
            ("shop".to_owned(), Badge::Prod),
            ("eks-production".to_owned(), Badge::LooksProd),
        ]
    );
    // The kubeconfig's current context is shown; the picker lists them all.
    assert_eq!(
        h.read(|app, _| app.context.clone()).as_deref(),
        Some("kind-dev")
    );
    h.cx.update(|window, cx| {
        h.app
            .update(cx, |app, cx| app.pick_context(&PickContext, window, cx));
    });
    h.cx.run_until_parked();
    // Switching is explicit, and says where it went.
    h.cx.update(|window, cx| {
        h.app
            .update(cx, |app, cx| app.switch_context("shop".into(), window, cx));
    });
    h.wait(|app| app.table.as_ref().is_some_and(|t| t.context == "shop"));
    let (badge, notices) = h.read(|app, _| (app.context_row().map(Badge::of), app.notices.clone()));
    assert_eq!(badge, Some(Badge::Prod));
    assert!(
        notices.contains(&"Now on shop (prod)".to_owned()),
        "{notices:?}"
    );
}

#[gpui::test]
fn listing_pods_renders_rows(cx: &mut TestAppContext) {
    let mut h = open(cx);
    assert_eq!(h.read(|app, _| app.kind().kind), "Pod");
    assert_eq!(h.grid_names(), ["api-2-a", "web-1"]);
    let columns = h.read(|app, cx| {
        app.objects
            .read(cx)
            .columns()
            .iter()
            .map(|c| c.title().to_string())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        columns,
        ["Name", "Ready", "Status", "Restarts", "Age", "Node"]
    );
    // The nav counts the other kinds.
    h.wait(|app| app.counts.get("Deployment") == Some(&1) && app.counts.get("Secret") == Some(&1));
    // Every namespace adds the NAMESPACE column.
    h.cx.update(|window, cx| {
        h.app
            .update(cx, |app, cx| app.set_namespace(None, window, cx));
    });
    h.wait(|app| app.table.as_ref().is_some_and(|t| t.namespace.is_none()) && !app.table_loading);
    let first = h.read(|app, _| app.table.as_ref().unwrap().columns[0].clone());
    assert_eq!(first, "NAMESPACE");
    // The namespaces came from `resource.list`.
    assert_eq!(
        h.read(|app, _| app.namespaces.clone()),
        ["default", "kube-system"]
    );
    // Logs of a pod.
    h.show_kind("Pod");
    h.pick("api-2-a");
    h.app.update(h.cx, |app, cx| app.set_tab(Tab::Logs, cx));
    h.wait(|app| app.detail.logs.is_some());
    let text = h.read(|app, _| app.detail.logs.as_ref().unwrap().text.clone());
    assert_eq!(text, "api starting\napi ready\n");
}

#[gpui::test]
fn secret_detail_is_masked(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.show_kind("Secret");
    h.pick("db");
    let yaml = h.read(|app, _| app.detail.yaml.clone().unwrap());
    assert!(yaml.contains("password: ••••"), "{yaml}");
    assert!(
        !yaml.contains(DB_PASSWORD_B64) && !yaml.contains("hunter2"),
        "{yaml}"
    );
    let object = h
        .read(|app, _| app.detail.object.clone().unwrap())
        .to_string();
    assert!(!object.contains(DB_PASSWORD_B64), "{object}");
    // Revealing is the user's, after a confirm; the values go with the
    // selection.
    h.cx.update(|window, cx| {
        h.app.update(cx, |app, cx| app.reveal_confirmed(window, cx));
    });
    h.wait(|app| app.detail.revealed.is_some());
    let password = h.read(|app, _| app.detail.revealed.as_ref().unwrap().data["password"].clone());
    assert_eq!(password, "hunter2");
    h.show_kind("Pod");
    assert!(h.read(|app, _| app.detail.revealed.is_none()));
}

#[gpui::test]
fn scale_by_the_user_runs_and_the_table_updates(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.show_kind("Deployment");
    assert_eq!(h.grid_names(), ["api"]);
    assert_eq!(h.column("Ready"), ["3/3"]);
    h.pick("api");
    assert_eq!(
        h.read(|app, _| app.detail.object.as_ref().map(model::replicas)),
        Some(3)
    );
    h.cx.update(|window, cx| {
        h.app
            .update(cx, |app, cx| app.scale_confirmed(5, window, cx));
    });
    h.wait(|app| app.notices.iter().any(|n| n.starts_with("Scaled")));
    let notices = h.read(|app, _| app.notices.clone());
    assert!(
        notices.contains(&"Scaled deployment/api: replicas 3 → 5".to_owned()),
        "{notices:?}"
    );
    let live = h.cluster.fake.get("Deployment", "default", "api").unwrap();
    assert_eq!(live["spec"]["replicas"], json!(5));
    let app = h.app.clone();
    wait_until(h.cx, |cx| {
        app.read_with(cx, |app, cx| list_column(app, cx, "Ready") == ["3/5"])
    });
    // The user's own change asked nothing, and the row stays selected.
    assert_eq!(h.read(|app, cx| app.approvals.read(cx).count()), 0);
    assert_eq!(
        h.read(|app, _| app.picked.as_ref().map(|p| p.name.clone()))
            .as_deref(),
        Some("api")
    );
}

#[gpui::test]
fn an_agents_apply_shows_the_diff_and_applies_once_allowed(cx: &mut TestAppContext) {
    let mut h = open(cx);
    let manifest = "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: cfg\ndata:\n  mode: slow\n";
    let call = h.api.invoke_as(Invocation::new(
        "resource.apply",
        json!({ "context": "kind-dev", "namespace": "default", "manifest": manifest }),
        Caller::Mcp {
            client: "claude-code".into(),
        },
    ));
    let approvals = h.read(|app, _| app.approvals.clone());
    wait_until(h.cx, |cx| approvals.read_with(cx, |a, _| a.count() == 1));
    let pending = approvals.read_with(h.cx, |a, _| a.pending()[0].clone());
    assert_eq!(pending.action, "resource.apply");
    let details: Vec<(String, String)> = CapstanPresenter
        .details(&pending)
        .into_iter()
        .map(|d| (d.label, d.value))
        .collect();
    assert!(
        details
            .iter()
            .any(|(l, v)| l == "Context" && v.starts_with("kind-dev")),
        "{details:?}"
    );
    assert!(
        details.contains(&("Namespace".into(), "default".into())),
        "{details:?}"
    );
    assert!(
        details.contains(&("Verb".into(), "apply".into())),
        "{details:?}"
    );
    let diff = CapstanPresenter.diff(&pending).unwrap();
    assert!(
        diff.contains("-  mode: fast") && diff.contains("+  mode: slow"),
        "{diff}"
    );
    assert_eq!(windlass_ui::diff::stats(&diff), (1, 1));
    // Nothing changed yet.
    let live = h.cluster.fake.get("ConfigMap", "default", "cfg").unwrap();
    assert_eq!(live["data"]["mode"], json!("fast"));
    let id = pending.approval_id.clone();
    h.cx.update(|window, cx| {
        approvals.update(cx, |a, cx| {
            a.respond(&id, ApprovalDecision::AllowOnce, window, cx);
        });
    });
    let out: Value = futures::executor::block_on(call).unwrap();
    assert_eq!(out["dry_run"], json!(false), "{out}");
    wait_until(h.cx, |cx| approvals.read_with(cx, |a, _| a.count() == 0));
    let live = h.cluster.fake.get("ConfigMap", "default", "cfg").unwrap();
    assert_eq!(live["data"]["mode"], json!("slow"));
}

#[gpui::test]
fn the_users_apply_runs_a_dry_run_first(cx: &mut TestAppContext) {
    let mut h = open(cx);
    let manifest = "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: cfg\ndata:\n  mode: slow\n";
    let editor = h.read(|app, _| app.manifest.clone());
    h.cx.update(|window, cx| {
        editor.update(cx, |s, cx| s.set_value(manifest, window, cx));
    });
    h.cx.update(|window, cx| h.app.update(cx, |app, cx| app.dry_run(window, cx)));
    h.wait(|app| app.dry_run.is_some());
    let (summary, diff) = h.read(|app, _| {
        let (_, out) = app.dry_run.as_ref().unwrap();
        (out.summary.clone(), out.diff.clone())
    });
    assert!(summary.contains("configmap/cfg"), "{summary}");
    assert!(diff.contains("+  mode: slow"), "{diff}");
    assert!(h.read(|app, cx| app.dry_run_current(cx)));
    // A dry run changes nothing.
    let live = h.cluster.fake.get("ConfigMap", "default", "cfg").unwrap();
    assert_eq!(live["data"]["mode"], json!("fast"));
    h.cx.update(|window, cx| {
        h.app
            .update(cx, |app, cx| app.apply_confirmed(manifest, window, cx));
    });
    h.wait(|app| app.notices.iter().any(|n| n.starts_with("Applied")));
    let live = h.cluster.fake.get("ConfigMap", "default", "cfg").unwrap();
    assert_eq!(live["data"]["mode"], json!("slow"));
}

#[gpui::test]
fn exec_shows_output(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.pick("api-2-a");
    h.app.update(h.cx, |app, cx| app.set_tab(Tab::Exec, cx));
    let command = h.read(|app, _| app.command.clone());
    h.cx.update(|window, cx| {
        command.update(cx, |s, cx| s.set_value("echo 'hello world'", window, cx));
    });
    h.cx.update(|window, cx| h.app.update(cx, |app, cx| app.run_exec(window, cx)));
    h.wait(|app| app.detail.exec.is_some() || app.detail.exec_error.is_some());
    let (stdout, code, error) = h.read(|app, _| {
        (
            app.detail.exec.as_ref().map(|o| o.stdout.clone()),
            app.detail.exec.as_ref().and_then(|o| o.exit_code),
            app.detail.exec_error.clone(),
        )
    });
    assert_eq!(error, None);
    assert_eq!(stdout.as_deref(), Some("hello world\n"));
    assert_eq!(code, Some(0));
}

#[gpui::test]
fn a_forward_appears_in_the_list_and_stops(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.show_kind("Service");
    h.pick("web");
    h.cx.update(|window, cx| {
        h.app
            .update(cx, |app, cx| app.forward_confirmed(None, window, cx));
    });
    h.wait(|app| app.forwards.len() == 1);
    let forward = h.read(|app, _| app.forwards[0].clone());
    assert_eq!(forward.target, "service/web");
    assert_eq!(
        (forward.port, forward.pod.as_str(), forward.pod_port),
        (80, "web-1", 8080)
    );
    assert!(
        forward.url.starts_with("http://127.0.0.1:"),
        "{}",
        forward.url
    );
    assert_eq!(forward.started_by, "you");
    h.app.update(h.cx, |app, cx| app.show(View::Forwards, cx));
    h.cx.update(|window, cx| {
        h.app.update(cx, |app, cx| {
            app.stop_forward(forward.id.clone(), window, cx)
        });
    });
    h.wait(|app| app.forwards.is_empty());
    let notices = h.read(|app, _| app.notices.clone());
    assert!(
        notices.contains(&format!("Stopped {}", forward.url)),
        "{notices:?}"
    );
}

#[gpui::test]
fn escape_closes_the_palette(cx: &mut TestAppContext) {
    use crate::ui::WindowExt as _;

    let h = open(cx);
    h.cx.update(|window, cx| {
        h.app.update(cx, |app, cx| {
            app.open_command_palette(&OpenCommandPalette, window, cx);
        });
    });
    h.cx.run_until_parked();
    assert!(h.cx.update(|window, cx| window.has_active_dialog(cx)));
    h.cx.simulate_keystrokes("escape");
    h.cx.run_until_parked();
    assert!(
        !h.cx.update(|window, cx| window.has_active_dialog(cx)),
        "Escape left the palette open"
    );
}

#[gpui::test]
fn the_palette_groups_entries_and_shows_their_keys(cx: &mut TestAppContext) {
    let h = open(cx);
    let entries = h.cx.update(|window, _| commands::entries(&[], window));
    let find = |title: &str| entries.iter().find(|e| e.title == title).unwrap();
    assert_eq!(find("Show Deployments").group, commands::NAVIGATION);
    assert_eq!(find("Switch namespace…").group, commands::CONTEXT);
    assert!(find("Refresh").shortcut.is_some());
    assert!(find("Switch context…").shortcut.is_some());
}

#[gpui::test]
fn apply_names_its_namespace_when_every_namespace_is_shown(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.cx.update(|window, cx| {
        h.app.update(cx, |app, cx| {
            app.set_namespace(Some(String::new()), window, cx);
        });
    });
    // A blank namespace is every namespace, never an empty label.
    assert_eq!(h.read(|app, _| app.namespace.clone()), None);
    h.app.update(h.cx, |app, cx| app.show(View::Apply, cx));
    let (namespace, fallback, input, place) = h.read(|app, _| {
        let (ns, fallback) = app.apply_namespace();
        (
            ns,
            fallback,
            app.apply_input("x").unwrap(),
            model::place_label(app.context.as_deref(), app.namespace.as_deref()),
        )
    });
    // kind-dev names no namespace of its own: `default`, and Apply says so.
    assert_eq!((namespace.as_str(), fallback), ("default", true));
    assert_eq!(input["namespace"], json!("default"));
    assert_eq!(place, "kind-dev · all namespaces");
}
