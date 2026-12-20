//! The app's handle on Quarry's actions: the kernel's
//! [`AppConnection`](windlass_ui::AppConnection) with Quarry's identity,
//! its `quarry` CLI and its embedded registry. The daemon first (started
//! with `quarry daemon start`, replaced when an older build runs it), else
//! the registry in this process, on its own tokio runtime
//! ([`RuntimeBackend`]: sqlx needs one, GPUI has its own executor).
//!
//! The daemon comes first because every client shares it: an agent's
//! write through `quarry mcp` raises its approval card in this window.
//! The UI never mutates state itself: every change is an action invoked
//! here, and `QUARRY_SECRET_*` variables go along with daemon calls, as
//! the CLI's do.

use std::{path::Path, sync::Arc};

use quarry_core::{ApprovalBroker, Options, QuarryEvent, WorkspaceHandle};
use quarry_daemon::{QUARRY, QuarryBackend};
use windlass_protocol::RegistryBackend;
use windlass_ui::{
    RuntimeBackend,
    connection::{AppConnection, ConnectOptions, DynBackend},
};

pub use windlass_ui::connection::Target;

/// The app's connection.
pub type Api = AppConnection<QuarryEvent>;

/// Quarry's connection options: the `quarry` CLI starts the daemon, the
/// embedded registry runs on its own runtime.
pub fn options() -> ConnectOptions<QuarryEvent> {
    ConnectOptions::new(QUARRY, "quarry", env!("CARGO_PKG_VERSION"), || {
        embedded(embedded_backend)
    })
    .forward_secret_env()
}

/// Picks the backend at startup (see the module docs). Blocks for up to a
/// few seconds while a daemon starts, so call it before the event loop.
pub fn connect(client: &str) -> Result<Api, String> {
    AppConnection::connect(options(), client)
}

/// `build`'s registry backend on a runtime of its own.
fn embedded(
    build: impl FnOnce() -> Result<Arc<QuarryBackend>, String>,
) -> Result<DynBackend<QuarryEvent>, String> {
    Ok(Arc::new(RuntimeBackend::build("quarry-app", build)?))
}

/// An embedded API over the registry `build` makes (tests): its own
/// runtime, the window's `Ui` caller.
#[cfg(test)]
pub fn with_backend(
    client: &str,
    build: impl FnOnce() -> Result<Arc<QuarryBackend>, String>,
) -> Result<Api, String> {
    Ok(AppConnection::with_backend(
        options(),
        embedded(build)?,
        client,
        "embedded registry",
    ))
}

/// Quarry's registry in this process: no default workspace (every call
/// names its own), the user's policy, secrets and audit log, and an
/// interactive approval broker, since this window answers approvals.
/// Inside a tokio runtime.
pub fn embedded_backend() -> Result<Arc<QuarryBackend>, String> {
    let audit = QUARRY.audit_log_path().and_then(|path| {
        quarry_core::audit::file_audit(&path)
            .inspect_err(|e| eprintln!("quarry: cannot open the audit log {}: {e}", path.display()))
            .ok()
            .map(|sink| -> Arc<dyn windlass_core::action::AuditSink> { Arc::new(sink) })
    });
    let registry = quarry_core::build(Options {
        workspace: WorkspaceHandle::none(),
        secrets: quarry_daemon::secret_store(),
        known: quarry_daemon::known_workspaces(),
        trust: quarry_daemon::connection_trust(),
        policy_file: QUARRY.policy_path(),
        audit,
        approvals: Some(ApprovalBroker::interactive()),
    })
    .map_err(|e| format!("cannot build Quarry's registry: {e}"))?;
    let backend = RegistryBackend::try_tokio(registry).map_err(|e| e.to_string())?;
    Ok(Arc::new(backend))
}

/// A workspace root as actions take it: absolute, as a string.
pub fn root_arg(root: &Path) -> String {
    root.display().to_string()
}
