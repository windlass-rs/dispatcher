//! Helpers shared by the integration tests.

#![allow(dead_code)]

pub mod neon;

use std::sync::Arc;

use quarry_core::{ConnectionTrust, Workspace};
use windlass_core::action::Caller;

/// The trusted connections as the user leaves them after storing their
/// secrets (`quarry connection password`): every connection of
/// `workspace` confirmed as its file says now.
pub fn trusted(workspace: &Workspace) -> Arc<ConnectionTrust> {
    let trust = ConnectionTrust::memory();
    let user = Caller::Cli {
        client: "test".into(),
    };
    for connection in workspace.connections().unwrap() {
        trust.trust(&user, workspace, &connection).unwrap();
    }
    Arc::new(trust)
}
