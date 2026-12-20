//! The app's handle on Capstan's actions: the kernel's
//! [`AppConnection`](windlass_ui::AppConnection) with Capstan's identity,
//! its `capstan` CLI and its embedded registry. The daemon first (started
//! with `capstan daemon start`, replaced when an older build runs it), else
//! the registry in this process, on its own tokio runtime
//! ([`RuntimeBackend`]: kube needs one, GPUI has its own executor).
//!
//! The daemon comes first because every client shares it: an agent's
//! change through `capstan mcp` raises its approval card in this window,
//! and the port forwards the window starts outlive it. The UI never talks
//! to a cluster itself: every read and change is an action invoked here.

use std::sync::Arc;

use capstan_core::{ApprovalBroker, CAPSTAN, Clusters, ConfigStore, Event, Options};
use windlass_core::{action::AuditSink, file_audit::FileAudit};
use windlass_protocol::{Backend, RegistryBackend};
use windlass_ui::{
    RuntimeBackend,
    connection::{AppConnection, ConnectOptions, DynBackend},
};

pub use windlass_ui::connection::Target;

/// The app's connection.
pub type Api = AppConnection<Event>;

/// What the embedded registry is served as.
pub type CapstanBackend = dyn Backend<Event = Event>;

/// Capstan's connection options: the `capstan` CLI starts the daemon, the
/// embedded registry runs on its own runtime. No secret variables to
/// forward: Capstan's credentials are the kubeconfig's.
pub fn options() -> ConnectOptions<Event> {
    ConnectOptions::new(CAPSTAN, "capstan", env!("CARGO_PKG_VERSION"), || {
        embedded(embedded_backend)
    })
}

/// Picks the backend at startup (see the module docs). Blocks for up to a
/// few seconds while a daemon starts, so call it before the event loop.
pub fn connect(client: &str) -> Result<Api, String> {
    AppConnection::connect(options(), client)
}

/// `build`'s registry backend on a runtime of its own.
fn embedded(
    build: impl FnOnce() -> Result<Arc<CapstanBackend>, String>,
) -> Result<DynBackend<Event>, String> {
    Ok(Arc::new(RuntimeBackend::build("capstan-app", build)?))
}

/// An embedded API over the registry `build` makes (tests): its own
/// runtime, the window's `Ui` caller.
#[cfg(test)]
pub fn with_backend(
    client: &str,
    build: impl FnOnce() -> Result<Arc<CapstanBackend>, String>,
) -> Result<Api, String> {
    Ok(AppConnection::with_backend(
        options(),
        embedded(build)?,
        client,
        "embedded registry",
    ))
}

/// Capstan's registry in this process: the user's kubeconfig
/// (`$KUBECONFIG` or `~/.kube/config`), `capstan.toml`, policy and audit
/// log (masked as the daemon's is), and an interactive approval broker,
/// since this window answers approvals. Inside a tokio runtime.
pub fn embedded_backend() -> Result<Arc<CapstanBackend>, String> {
    let audit = CAPSTAN.audit_log_path().and_then(|path| {
        FileAudit::for_product::<capstan_core::Capstan>(&path)
            .open()
            .inspect_err(|e| {
                eprintln!("capstan: cannot open the audit log {}: {e}", path.display());
            })
            .ok()
            .map(|sink| -> Arc<dyn AuditSink> { Arc::new(sink) })
    });
    let registry = capstan_core::registry(Options {
        clusters: Arc::new(Clusters::from_env()),
        config: ConfigStore::new(capstan_core::config_path()),
        policy_file: CAPSTAN.policy_path(),
        audit,
        broker: ApprovalBroker::interactive(),
    })
    .map_err(|e| format!("cannot build Capstan's registry: {e}"))?;
    let backend = RegistryBackend::try_tokio(registry).map_err(|e| e.to_string())?;
    Ok(Arc::new(backend))
}
