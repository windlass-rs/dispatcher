//! The app mesh's tool, `windlass` (docs/plans/windlass.md, "App mesh";
//! ARCHITECTURE.md §15): one place for what every Windlass app on this
//! computer shares, each piece opt-in.
//!
//! - `windlass apps`: the running apps, from their discovery entries
//!   (`windlass_protocol::mesh`).
//! - `windlass approvals [list|watch|allow|deny]`: one approvals inbox
//!   (`windlass_cli::inbox`), each approval answered through its own app's
//!   daemon, so each app's policy and audit apply.
//! - `windlass mcp`: one optional MCP server over stdio ([`proxy`]) that
//!   offers every running app's tools as `<app>.<tool>`; `windlass mcp
//!   config --client ...` writes a client's config for it.
//!
//! There is no shared process: the binary holds no state, and every app
//! keeps its own daemon, socket, keychain items and MCP server.

pub mod proxy;
#[cfg(feature = "test-app")]
#[doc(hidden)]
pub mod test_app;

use std::sync::LazyLock;

use windlass_cli::CliApp;
use windlass_protocol::AppIdentity;

/// The tool's own identity: its handshake name and the name its MCP server
/// reports (`windlass`). It has no daemon.
pub const WINDLASS: AppIdentity = AppIdentity::new(
    "windlass",
    "Windlass",
    "WINDLASS",
    env!("CARGO_PKG_VERSION"),
);

static APP: LazyLock<CliApp> = LazyLock::new(|| {
    CliApp::new(WINDLASS, "windlass", env!("CARGO_PKG_VERSION"))
        .with_approvals_not_running("no Windlass app is running")
});

/// The `windlass` CLI, as the kernel's CLI helpers see it.
pub fn app() -> &'static CliApp {
    &APP
}
