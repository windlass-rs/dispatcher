//! App tests against an embedded registry on a temp SQLite workspace:
//! memory secrets, no policy or audit file, no daemon, no keychain. The
//! registry is built here, so nothing reads `XDG_*`, `QUARRY_*` or agent
//! variables; the window never remembers its workspaces.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{sync::Arc, time::Duration};

use gpui::{TestAppContext, VisualTestContext};
use quarry_core::{
    ApprovalBroker, ConnectionFile, Engine, KnownWorkspaces, Options, Workspace, WorkspaceHandle,
};
use serde_json::json;
use windlass_core::{
    action::{ApprovalDecision, Caller, Invocation},
    secrets::MemorySecretStore,
};
use windlass_protocol::RegistryBackend;

use super::*;
use crate::{model, results::Outcome};

/// A workspace with one SQLite connection, `local`, approved for agents,
/// and `shop-k8s`, a Postgres one through a Capstan port forward.
fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::init(dir.path(), Some("test")).unwrap();
    workspace
        .write_connection(
            "local",
            &ConnectionFile {
                engine: Engine::Sqlite,
                host: None,
                port: None,
                database: None,
                user: None,
                path: Some("app.db".into()),
                sslmode: None,
                tags: vec!["dev".into()],
                neon: None,
            },
        )
        .unwrap();
    std::fs::write(
        dir.path().join("connections/shop-k8s.toml"),
        "engine = \"postgres\"\ndatabase = \"shop\"\nuser = \"app\"\n\
         via = { capstan = \"svc/postgres\", context = \"kind-demo\", namespace = \"shop\", port = 5432 }\n",
    )
    .unwrap();
    dir
}

fn api(root: &std::path::Path) -> Api {
    let root = root.to_path_buf();
    crate::api::with_backend("test", move || {
        let known = Arc::new(KnownWorkspaces::memory());
        known.add(&Workspace::open(&root).unwrap()).unwrap();
        let registry = quarry_core::build(Options {
            workspace: WorkspaceHandle::none(),
            secrets: Arc::new(MemorySecretStore::new()),
            known,
            // Capstan, in a mesh directory where it never runs.
            trust: Arc::new(
                quarry_core::ConnectionTrust::memory().with_capstan(Arc::new(
                    quarry_core::capstan::CapstanMesh::new(
                        windlass_protocol::mesh::Link::new("capstan", &quarry_daemon::QUARRY)
                            .in_dir(root.join(".no-mesh")),
                    ),
                )),
            ),
            policy_file: None,
            audit: None,
            approvals: Some(ApprovalBroker::interactive()),
        })
        .map_err(|e| e.to_string())?;
        let backend: Arc<quarry_daemon::QuarryBackend> =
            Arc::new(RegistryBackend::try_tokio(registry).map_err(|e| e.to_string())?);
        Ok(backend)
    })
    .unwrap()
}

/// Runs the GPUI executor until `done` holds; actions run on the API's
/// tokio threads, so this also waits in real time.
fn wait_until(cx: &mut VisualTestContext, mut done: impl FnMut(&mut VisualTestContext) -> bool) {
    for _ in 0..500 {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for the backend");
}

struct Harness<'a> {
    api: Api,
    app: Entity<QuarryApp>,
    cx: &'a mut VisualTestContext,
    dir: tempfile::TempDir,
}

fn open(cx: &mut TestAppContext) -> Harness<'_> {
    cx.executor().allow_parking();
    cx.update(init);
    let dir = workspace();
    let api = api(dir.path());
    let seeded = futures::executor::block_on(api.invoke(
        "query.run",
        json!({
            "workspace": root_arg(dir.path()),
            "connection": "local",
            "sql": "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL); \
                    INSERT INTO users (name) VALUES ('ada'), ('linus')",
        }),
    ));
    seeded.unwrap();
    let root = dir.path().to_path_buf();
    let window_api = api.clone();
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let app_slot = slot.clone();
    let (_root, cx) = cx.add_window_view(move |window, cx| {
        let app = cx.new(|cx| QuarryApp::new(window_api, false, vec![root], window, cx));
        *app_slot.borrow_mut() = Some(app.clone());
        ui::Root::new(app, window, cx)
    });
    let app: Entity<QuarryApp> = slot.borrow_mut().take().unwrap();
    // The tree loads the workspace and the editor picks its connection.
    wait_until(cx, |cx| {
        app.read_with(cx, |app, cx| app.editor.read(cx).connection.is_some())
    });
    Harness { api, app, cx, dir }
}

impl Harness<'_> {
    fn type_sql(&mut self, sql: &str) {
        let editor = self.app.read_with(self.cx, |app, _| app.editor.clone());
        let sql = sql.to_owned();
        self.cx.update(|window, cx| {
            editor.update(cx, |e, cx| e.set_text(sql, None, window, cx));
        });
    }

    fn run(&mut self) {
        let app = self.app.clone();
        self.cx.update(|window, cx| {
            app.update(cx, |app, cx| app.run_statement(&RunStatement, window, cx));
        });
        wait_until(self.cx, |cx| {
            app.read_with(cx, |app, cx| {
                !matches!(
                    app.results.read(cx).outcome,
                    Outcome::Running(_) | Outcome::Empty
                )
            })
        });
    }

    fn results<R>(&mut self, f: impl FnOnce(&Results, &App) -> R) -> R {
        self.app
            .read_with(self.cx, |app, cx| f(app.results.read(cx), cx))
    }

    fn rows_affected(&mut self) -> Option<u64> {
        self.results(|r, _| match &r.outcome {
            Outcome::Rows { out, .. } => Some(out.rows_affected),
            _ => None,
        })
    }

    fn grid(&mut self) -> windlass_ui::grid::GridData {
        self.results(|r, cx| ui::grid::data(&r.grid, cx))
    }

    fn count_users(&mut self) -> u64 {
        let out = futures::executor::block_on(self.api.call::<QueryRunOutput>(
            "query.run",
            json!({
                "workspace": root_arg(self.dir.path()),
                "connection": "local",
                "sql": "SELECT count(*) AS n FROM users",
            }),
        ))
        .unwrap();
        out.result_sets[0].rows[0][0].as_u64().unwrap()
    }
}

#[gpui::test]
fn the_tree_shows_the_workspace_and_its_schema(cx: &mut TestAppContext) {
    let h = open(cx);
    let sidebar = h.app.read_with(h.cx, |app, _| app.sidebar.clone());
    let root = h.dir.path().to_path_buf();
    // Expanding the connection loads its tables.
    sidebar.update(h.cx, |s, cx| {
        s.click(&model::NodeId::Connection(root.clone(), "local".into()), cx);
    });
    wait_until(h.cx, |cx| {
        sidebar.read_with(cx, |s, _| s.rows().iter().any(|r| r.label == "users"))
    });
    let rows = sidebar.read_with(h.cx, |s, _| s.rows());
    let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels[..3], ["test", "local", "users"], "{labels:?}");
    // connection.test answered.
    wait_until(h.cx, |cx| {
        sidebar.read_with(cx, |s, _| {
            s.rows()
                .iter()
                .any(|r| matches!(r.status, Some(model::ConnStatus::Ok { .. })))
        })
    });
}

#[gpui::test]
fn running_a_query_shows_rows(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.type_sql("SELECT id, name FROM users ORDER BY id;\nSELECT 2");
    let preview = h.app.read_with(h.cx, |app, cx| {
        app.editor.read(cx).preview().map(|p| p.label())
    });
    assert_eq!(preview.as_deref(), Some("read · 1 statement"));
    h.run();
    let grid = h.grid();
    let names: Vec<&str> = grid.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "name"]);
    assert_eq!(
        grid.rows,
        [vec![json!(1), json!("ada")], vec![json!(2), json!("linus")]]
    );
    let summary = h.results(|r, _| match &r.outcome {
        Outcome::Rows { out, .. } => crate::model::run_summary(out),
        _ => String::new(),
    });
    assert!(summary.starts_with("read · 2 rows · "), "{summary}");
    // A selected cell copies as TSV, its row as JSON.
    let state = h.results(|r, _| r.grid.clone());
    h.cx.update(|_, cx| ui::grid::select_cell(&state, 1, 1, cx));
    assert_eq!(
        h.results(|r, cx| r.copy_text(false, cx)).as_deref(),
        Some("linus")
    );
    h.cx.update(|_, cx| ui::grid::select_row(&state, 0, cx));
    let row: serde_json::Value =
        serde_json::from_str(&h.results(|r, cx| r.copy_text(true, cx)).unwrap()).unwrap();
    assert_eq!(row, json!({ "id": 1, "name": "ada" }));
}

#[gpui::test]
fn a_write_by_the_user_runs(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.type_sql("INSERT INTO users (name) VALUES ('grace')");
    let preview = h.app.read_with(h.cx, |app, cx| {
        app.editor.read(cx).preview().map(|p| p.label())
    });
    assert_eq!(preview.as_deref(), Some("write · 1 statement"));
    h.run();
    assert_eq!(h.rows_affected(), Some(1));
    assert_eq!(h.count_users(), 3);
    assert_eq!(
        h.app
            .read_with(h.cx, |app, cx| app.approvals.read(cx).count()),
        0
    );
}

#[gpui::test]
fn an_agents_write_asks_and_can_be_allowed(cx: &mut TestAppContext) {
    let mut h = open(cx);
    let call = h.api.invoke_as(Invocation::new(
        "query.run",
        json!({
            "workspace": root_arg(h.dir.path()),
            "connection": "local",
            "sql": "DELETE FROM users WHERE id = 1",
        }),
        Caller::Mcp {
            client: "claude-code".into(),
        },
    ));
    let approvals = h.app.read_with(h.cx, |app, _| app.approvals.clone());
    wait_until(h.cx, |cx| approvals.read_with(cx, |a, _| a.count() == 1));
    let pending = approvals.read_with(h.cx, |a, _| a.pending()[0].clone());
    assert_eq!(pending.action, "query.run");
    // The card shows the database target.
    let details: Vec<(String, String)> = windlass_ui::approvals::ApprovalPresenter::details(
        &crate::approvals::QuarryPresenter,
        &pending,
    )
    .into_iter()
    .map(|d| (d.label, d.value))
    .collect();
    assert!(
        details.contains(&("Connection".into(), "local".into())),
        "{details:?}"
    );
    assert!(
        details.contains(&("Kind".into(), "write".into())),
        "{details:?}"
    );
    assert!(
        details.contains(&("Statement".into(), "DELETE FROM users WHERE id = 1".into())),
        "{details:?}"
    );
    // Nothing ran yet.
    assert_eq!(h.count_users(), 2);
    let id = pending.approval_id.clone();
    h.cx.update(|window, cx| {
        approvals.update(cx, |a, cx| {
            a.respond(&id, ApprovalDecision::AllowOnce, window, cx)
        });
    });
    let out = futures::executor::block_on(call).unwrap();
    assert_eq!(out["rows_affected"], json!(1));
    wait_until(h.cx, |cx| approvals.read_with(cx, |a, _| a.count() == 0));
    assert_eq!(h.count_users(), 1);
}

#[gpui::test]
fn errors_render(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.type_sql("SELECT * FROM nowhere");
    h.run();
    let error = h.results(|r, _| match &r.outcome {
        Outcome::Error(message) => message.clone(),
        _ => String::new(),
    });
    assert!(error.contains("nowhere"), "{error}");
}

/// The status of connection `name` in the tree, and its row's detail.
fn status_of(
    sidebar: &Entity<Sidebar>,
    cx: &mut VisualTestContext,
    name: &str,
) -> Option<(model::ConnStatus, String)> {
    sidebar.read_with(cx, |s, _| {
        s.rows()
            .into_iter()
            .find(|r| r.kind == model::RowKind::Connection && r.label == name)
            .and_then(|r| r.status.map(|status| (status, r.detail)))
    })
}

#[gpui::test]
fn a_connection_through_capstan_connects_only_when_asked(cx: &mut TestAppContext) {
    let h = open(cx);
    let sidebar = h.app.read_with(h.cx, |app, _| app.sidebar.clone());
    let root = h.dir.path().to_path_buf();
    // Opening the window tests the other connections, never this one:
    // that would ask Capstan for a port forward (and Capstan its user).
    wait_until(h.cx, |cx| {
        matches!(
            status_of(&sidebar, cx, "local"),
            Some((model::ConnStatus::Ok { .. }, _))
        )
    });
    for _ in 0..20 {
        h.cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let (status, detail) = status_of(&sidebar, h.cx, "shop-k8s").unwrap();
    assert_eq!(status, model::ConnStatus::NotConnected);
    assert_eq!(detail, "postgres · through Capstan · not connected");
    // A refresh doesn't either.
    sidebar.update(h.cx, |s, cx| s.refresh(cx));
    h.cx.run_until_parked();
    std::thread::sleep(Duration::from_millis(50));
    h.cx.run_until_parked();
    assert_eq!(
        status_of(&sidebar, h.cx, "shop-k8s").unwrap().0,
        model::ConnStatus::NotConnected
    );

    // Expanding it connects; Capstan isn't running, and the tree says so
    // in words, with a retry.
    let id = model::NodeId::Connection(root.clone(), "shop-k8s".into());
    sidebar.update(h.cx, |s, cx| s.click(&id, cx));
    let failed = |cx: &mut VisualTestContext| {
        matches!(
            status_of(&sidebar, cx, "shop-k8s"),
            Some((model::ConnStatus::Failed(_), _))
        )
    };
    wait_until(h.cx, failed);
    let rows = sidebar.read_with(h.cx, |s, _| s.rows());
    let note = rows
        .iter()
        .find(|r| r.id == model::NodeId::Note(Box::new(id.clone())))
        .unwrap();
    assert_eq!(note.kind, model::RowKind::Error);
    assert!(
        note.label.starts_with("Capstan isn't running.") && note.label.ends_with("then retry."),
        "{note:?}"
    );
    assert_eq!(note.detail, "Click to retry");

    // Clicking the line tries again.
    let note_id = note.id.clone();
    sidebar.update(h.cx, |s, cx| s.click(&note_id, cx));
    assert_eq!(
        status_of(&sidebar, h.cx, "shop-k8s").unwrap().0,
        model::ConnStatus::Testing
    );
    wait_until(h.cx, failed);
}
