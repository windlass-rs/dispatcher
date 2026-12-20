//! `mesh::Link`: a typed, cached cross-app connection, against an
//! in-process server whose mesh is a temp directory (`ServerConfig::mesh_dir`).
//! The calls use a contract type (a `RemoteAction` that isn't an `Action`),
//! as an app's contract crate would.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;
use windlass_core::Product;
use windlass_core::action::{
    ActionContext, ActionError, ActionSpec, CancellationToken, Registry, SideEffect,
};
use windlass_core::events::Event;
use windlass_protocol::mesh::{self, AppEntry, Link, LinkError};
use windlass_protocol::{
    AppIdentity, Backend, ClientInfo, ClientKind, RegistryBackend, RemoteAction, ServerConfig,
    serve_with_config,
};

enum Notes {}

impl Product for Notes {
    type Event = Event;
    const NO_RESPONDER_MESSAGE: &'static str = "nobody can answer";
    const APPROVAL_HINT: &'static str = "answer in Notes";
    const NO_RESPONDER_REASON: &'static str = "no Notes window is open";
    const NO_RESPONDER_ADVICE: &'static str = "Ask the user to open Notes, then retry.";
    const SECRET_ENV_PREFIX: &'static str = "NOTES_SECRET_";
}

const NOTES: AppIdentity = AppIdentity::new("notes", "Notes", "NOTES", "0.1.0");
/// The calling app: this test process is its "daemon" (its entry names
/// our pid).
const PAD: AppIdentity = AppIdentity::new("pad", "Pad", "PAD", "0.1.0");
/// An app with no entry: this process can't pass for it.
const GHOST: AppIdentity = AppIdentity::new("ghost", "Ghost", "GHOST", "0.1.0");

/// The contract: `notes.whoami`, as a caller sees it.
struct WhoAmI;

#[derive(Serialize)]
struct WhoAmIInput {
    tag: String,
}

#[derive(Deserialize)]
struct WhoAmIOutput {
    caller: Value,
    tag: String,
}

impl RemoteAction for WhoAmI {
    const ID: &'static str = "notes.whoami";
    type Input = WhoAmIInput;
    type Output = WhoAmIOutput;
}

fn registry() -> Arc<Registry<Notes>> {
    let spec = ActionSpec {
        id: "notes.whoami".parse().unwrap(),
        title: "Who am I".into(),
        description: "The caller, and the tag sent.".into(),
        side_effect: SideEffect::Read,
        long_running: false,
        input_schema: json!({ "type": "object" }),
        output_schema: json!({}),
    };
    let handler = |cx: ActionContext, input: Value| {
        let caller = serde_json::to_value(cx.caller()).unwrap();
        async move { Ok::<_, ActionError>(json!({ "caller": caller, "tag": input["tag"] })) }
            .boxed()
    };
    // Who may call isn't under test here: the caller is.
    let mut builder = Registry::<Notes>::builder().policy(windlass_core::action::AllowAll);
    builder.register_dynamic(spec, Arc::new(handler)).unwrap();
    builder.build()
}

struct Server {
    shutdown: CancellationToken,
    task: JoinHandle<std::io::Result<()>>,
    _entry: mesh::Registration,
}

impl Server {
    /// Notes' daemon on `socket`, advertised in `apps`, checking app
    /// connections against `apps`.
    fn start(socket: &Path, apps: &Path) -> Self {
        let _ = std::fs::remove_file(socket);
        let listener = UnixListener::bind(socket).unwrap();
        let backend: Arc<dyn Backend<Event = Event>> = Arc::new(RegistryBackend::tokio(registry()));
        let shutdown = CancellationToken::new();
        let config = ServerConfig {
            mesh_dir: Some(apps.to_owned()),
            ..ServerConfig::new(&NOTES)
        };
        let task = tokio::spawn(serve_with_config(
            listener,
            backend,
            shutdown.clone(),
            config,
        ));
        let entry = mesh::register_in(apps, &AppEntry::new(&NOTES, socket)).unwrap();
        Self {
            shutdown,
            task,
            _entry: entry,
        }
    }

    async fn stop(self) {
        self.shutdown.cancel();
        let _ = self.task.await;
    }
}

fn input(tag: &str) -> WhoAmIInput {
    WhoAmIInput { tag: tag.into() }
}

fn paths(dir: &Path) -> (PathBuf, PathBuf) {
    (dir.join("notes.sock"), dir.join("apps"))
}

#[tokio::test]
async fn a_link_calls_as_the_verified_app_and_reconnects() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, apps) = paths(dir.path());
    // This process is pad's advertised daemon (with a live socket, or
    // discovery would drop its entry as stale).
    let pad_socket = dir.path().join("pad.sock");
    let _pad_listener = std::os::unix::net::UnixListener::bind(&pad_socket).unwrap();
    let _pad = mesh::register_in(&apps, &AppEntry::new(&PAD, &pad_socket)).unwrap();

    let link = Link::new("notes", &PAD).in_dir(&apps);
    assert_eq!(link.app(), "notes");
    let err = link.call::<WhoAmI>(input("early")).await.err().unwrap();
    assert!(
        matches!(&err, LinkError::NotRunning { app } if app == "notes"),
        "{err}"
    );
    let action = err.into_action_error();
    assert_eq!(
        action.details.unwrap()["mesh"],
        json!({ "app": "notes", "state": "not_running" })
    );

    let server = Server::start(&socket, &apps);
    let out = link.call::<WhoAmI>(input("one")).await.unwrap();
    assert_eq!(out.caller, json!({ "kind": "mcp", "client": "app:pad" }));
    assert_eq!(out.tag, "one");

    // The callee restarts: the cached connection is dead, and the next call
    // (which never ran on it) goes through on a new one.
    server.stop().await;
    let server = Server::start(&socket, &apps);
    // (Long enough for the old connection's reader to see it close.)
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let out = link.call::<WhoAmI>(input("two")).await.unwrap();
    assert_eq!(out.tag, "two");
    server.stop().await;
}

#[tokio::test]
async fn a_process_that_isnt_the_apps_daemon_is_refused_or_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, apps) = paths(dir.path());
    let server = Server::start(&socket, &apps);

    // No entry names this process as ghost: refused as `app:ghost`.
    let link = Link::new("notes", &GHOST).in_dir(&apps);
    let err = link.call::<WhoAmI>(input("x")).await.err().unwrap();
    assert!(matches!(err, LinkError::Connect { .. }), "{err}");
    assert!(err.to_string().contains("cannot connect as app"), "{err}");

    // With a fallback, it calls as that (least trusted) client instead.
    let link = Link::new("notes", &GHOST)
        .in_dir(&apps)
        .unverified_as(ClientInfo::new("ghost", ClientKind::Other, "0.1.0"));
    let out = link.call::<WhoAmI>(input("y")).await.unwrap();
    assert_eq!(
        out.caller,
        json!({ "kind": "mcp", "client": "other:ghost" })
    );

    // The server's own mesh directory decides, not the windlass home: an
    // entry for pad elsewhere doesn't make this process pad here.
    let elsewhere = dir.path().join("elsewhere");
    let _pad = mesh::register_in(&elsewhere, &AppEntry::new(&PAD, dir.path().join("p"))).unwrap();
    let err = Link::new("notes", &PAD)
        .in_dir(&apps)
        .call::<WhoAmI>(input("z"))
        .await
        .err()
        .unwrap();
    assert!(err.to_string().contains("no such app"), "{err}");
    server.stop().await;
}
