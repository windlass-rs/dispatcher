//! The app's handle on the backend (ARCHITECTURE.md §2b, §7): the daemon,
//! started on demand, otherwise an embedded [`Host`]. The connection
//! itself is the Windlass shell's ([`AppConnection`]); this module gives it
//! Dispatcher's identity, the `dispatch` CLI and the embedded host.
//!
//! Startup ([`Api::connect`]), in order:
//! 1. `DISPATCHER_NO_DAEMON` set to anything but `0`: embedded.
//! 2. A daemon answers on the socket: use it.
//! 3. Start one with `dispatch daemon start` (the `dispatch` binary next to
//!    the app's executable, else on `PATH`) and wait for its socket.
//! 4. Fall back to an embedded host with interactive approvals: the app is a
//!    UI and answers them itself.
//!
//! A daemon started by another build is checked right after the handshake
//! (ARCHITECTURE.md §2b, "Upgrades"): an outdated, idle one is replaced by
//! the bundled `dispatch` (compared with `dispatch build-id`, not with the
//! app); a busy one is kept and the window shows [`Api::startup_notice`].
//!
//! The daemon comes first because every client (CLI, MCP clients, other
//! windows) shares it: approvals an MCP client raises reach this window,
//! the CLI's sends show up live, and agent runs outlive the window.
//!
//! Every call returns a `'static` future that any executor can await, so
//! views await them from GPUI's `cx.spawn` (ARCHITECTURE.md §3). The UI never
//! mutates state itself: every change is an invocation made here.

use std::{ops::Deref, sync::Arc};

use dispatcher_core::{action::ActionError, events::Event};
use dispatcher_host::{ApprovalMode, Host};
#[cfg(test)]
use dispatcher_protocol::Backend;
use dispatcher_protocol::DISPATCHER;
use futures::future::{BoxFuture, FutureExt as _};
use serde_json::Value;
use windlass_ui::connection::{AppConnection, ConnectOptions, DynBackend};

pub use windlass_ui::connection::{BackendMode, Notice, Target, decode};

/// A cloneable handle on the backend, plus the caller every invocation from
/// this window runs as. Clones share one connection: after
/// [`reconnect`](AppConnection::reconnect), every view talks to the new
/// backend. Everything but startup is [`AppConnection`]'s.
#[derive(Clone, Debug)]
pub struct Api(AppConnection<Event>);

impl Deref for Api {
    type Target = AppConnection<Event>;

    fn deref(&self) -> &AppConnection<Event> {
        &self.0
    }
}

/// Dispatcher's connection options: `dispatch` starts the daemon, the
/// embedded host answers approvals interactively.
fn options() -> ConnectOptions<Event> {
    ConnectOptions::new(DISPATCHER, "dispatch", env!("CARGO_PKG_VERSION"), || {
        embedded_host().map(|host| -> DynBackend<Event> { host })
    })
}

impl Api {
    /// Wraps an in-process backend (a test host).
    #[cfg(test)]
    pub fn embedded(backend: Arc<dyn Backend>, client: impl Into<String>) -> Self {
        Self(AppConnection::with_backend(
            options(),
            backend,
            client,
            "embedded host",
        ))
    }

    /// Picks the backend at startup (see the module docs for the order).
    /// Blocks for up to a few seconds while a daemon starts, so call it
    /// before the event loop runs.
    pub fn connect(client: &str) -> Result<Self, String> {
        AppConnection::connect(options(), client).map(Self)
    }

    /// Swaps in another in-process backend (tests of the reconnect path).
    #[cfg(test)]
    pub fn replace_backend(&self, backend: Arc<dyn Backend>, note: &str) {
        self.0.replace_backend(backend, note);
    }

    /// Creates the demo workspace (`dispatch init --example`) in `dir`
    /// through this backend's actions.
    pub fn create_demo_workspace(
        &self,
        dir: std::path::PathBuf,
    ) -> BoxFuture<'static, Result<dispatcher_core::actions::OpenWorkspaceOutput, ActionError>>
    {
        let backend = self.backend();
        let caller = self.caller();
        async move {
            dispatcher_host::example::create_demo_workspace(&backend, caller, &dir, None).await
        }
        .boxed()
    }
}

/// The Windlass shell's views (the approval cards) run actions through it.
impl windlass_ui::ActionClient for Api {
    fn invoke(&self, action: &str, input: Value) -> BoxFuture<'static, Result<Value, ActionError>> {
        self.0.invoke(action, input)
    }
}

/// Whether `DISPATCHER_NO_DAEMON` asks for an embedded host.
pub fn no_daemon() -> bool {
    options().no_daemon()
}

/// A new embedded host. The app answers approvals itself, so agent and MCP
/// writes park for this window instead of being denied at once. It can
/// install the browser's native host with the bundled `dispatch`.
fn embedded_host() -> Result<Arc<Host>, String> {
    let mut builder = Host::builder().approvals(ApprovalMode::Interactive);
    if let Some(path) = dispatcher_host::known_workspaces_path() {
        builder = builder.known_workspaces_file(path);
    }
    if let Some(path) = dispatcher_host::secret_hosts_path() {
        builder = builder.secret_hosts_file(path);
    }
    #[cfg(unix)]
    if let (Some(exe), Ok(socket)) = (find_dispatch(), DISPATCHER.default_socket_path()) {
        builder = builder.native_host(exe, socket);
    }
    builder
        .build()
        .map(Arc::new)
        .map_err(|e| format!("cannot start the embedded host: {e}"))
}

/// The `dispatch` binary: next to the app's executable (an app bundle or a
/// cargo target dir), else on `PATH`.
#[cfg(unix)]
pub fn find_dispatch() -> Option<std::path::PathBuf> {
    windlass_ui::connection::find_binary("dispatch")
}

#[cfg(not(unix))]
pub fn find_dispatch() -> Option<std::path::PathBuf> {
    None
}
