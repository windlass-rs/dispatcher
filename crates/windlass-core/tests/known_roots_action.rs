//! `workspace.list`: the approved roots, for the user's own clients only.

#![allow(clippy::unwrap_used)]

use serde_json::json;
use windlass_core::Product;
use windlass_core::action::{Caller, ErrorCode, Invocation, Registry};
use windlass_core::known_roots::{KnownRoots, register_list_known_roots};

enum Notes {}

impl Product for Notes {
    type Event = windlass_core::events::Event;
    const NO_RESPONDER_MESSAGE: &'static str = "nobody can answer approvals here";
    const APPROVAL_HINT: &'static str = "answer approvals in Notes";
    const NO_RESPONDER_REASON: &'static str = "no Notes window is open";
    const NO_RESPONDER_ADVICE: &'static str = "Ask the user to open Notes, then retry.";
    const SECRET_ENV_PREFIX: &'static str = "NOTES_SECRET_";
}

#[test]
fn lists_the_approved_roots_to_the_user_only() {
    let dir = tempfile::tempdir().unwrap();
    let roots = KnownRoots::memory();
    let cli = Caller::Cli { client: "t".into() };
    roots.add(&cli, dir.path(), "notes-1").unwrap();
    let mut builder = Registry::<Notes>::builder();
    builder.insert_service(roots);
    register_list_known_roots::<Notes, KnownRoots>(&mut builder, |spec| {
        spec.description = "Lists the approved notebooks.".into();
    })
    .unwrap();
    let registry = builder.build();
    let spec = registry.spec("workspace.list").unwrap();
    assert_eq!(spec.description, "Lists the approved notebooks.");

    let out = futures::executor::block_on(registry.invoke(Invocation::new(
        "workspace.list",
        json!({}),
        cli,
    )))
    .unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    assert_eq!(
        out,
        json!({ "workspaces": [{ "root": root.display().to_string(), "id": "notes-1" }] })
    );

    let agent = Caller::AgentCli {
        harness: "claude-code".into(),
    };
    let err = futures::executor::block_on(registry.invoke(Invocation::new(
        "workspace.list",
        json!({}),
        agent,
    )))
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::Denied);
}
