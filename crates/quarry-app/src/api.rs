//! The app's handle on Quarry's actions: the per-user daemon, started on
//! demand, otherwise an embedded registry.
//!
//! Startup ([`Api::connect`]), in order:
//! 1. `QUARRY_NO_DAEMON` set to anything but `0`: embedded.
//! 2. A daemon answers on Quarry's socket: use it.
//! 3. Start one with `quarry daemon run --detached` (the `quarry` binary
//!    next to the app's executable, else on `PATH`) and wait for it.
//! 4. Fall back to an embedded registry with an interactive approval
//!    broker: the app is a UI and answers approvals itself.
//!
//! The daemon comes first because every client shares it: an agent's
//! write through `quarry mcp` raises its approval card in this window.
//!
//! Every call runs on the API's own tokio runtime (sqlx and the daemon
//! client need one) and returns a `'static` future any executor can await,
//! so views await them from GPUI's `cx.spawn`. The UI never mutates state
//! itself: every change is an action invoked here.

use std::{
    fmt,
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};

use futures::future::{BoxFuture, FutureExt as _};
use quarry_core::{ApprovalBroker, Options, QuarryEvent, WorkspaceHandle};
use quarry_daemon::{QUARRY, QuarryBackend};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use windlass_core::action::{ActionError, ActionSpec, Caller, Invocation};
use windlass_protocol::{EventStream, RegistryBackend};

pub use windlass_ui::status::BackendMode;

/// Set (to anything but `0`) to skip the daemon and run embedded.
pub const NO_DAEMON_ENV: &str = "QUARRY_NO_DAEMON";

/// How long the app waits for a daemon it started.
const DAEMON_START_TIMEOUT: Duration = Duration::from_secs(6);

/// Shuts the runtime down without blocking, so dropping it is safe
/// anywhere (inside a task included).
struct RuntimeGuard(Option<tokio::runtime::Runtime>);

impl Drop for RuntimeGuard {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

impl RuntimeGuard {
    fn handle(&self) -> Option<tokio::runtime::Handle> {
        self.0.as_ref().map(|r| r.handle().clone())
    }
}

/// One connection: the backend, how it was chosen and the runtime it runs
/// on.
struct Conn {
    backend: Arc<QuarryBackend>,
    mode: BackendMode,
    note: String,
    caller: Caller,
    runtime: Arc<RuntimeGuard>,
}

/// Where [`Api::reconnect`] goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// The daemon on the default socket; with `start`, start it first.
    Daemon { start: bool },
    /// An embedded registry.
    Embedded,
}

/// A cloneable handle on the backend. Clones share one connection: after
/// [`Api::reconnect`], every view talks to the new backend.
#[derive(Clone)]
pub struct Api {
    conn: Arc<RwLock<Arc<Conn>>>,
    client: String,
}

impl fmt::Debug for Api {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let conn = self.current();
        f.debug_struct("Api")
            .field("mode", &conn.mode)
            .field("caller", &conn.caller)
            .finish_non_exhaustive()
    }
}

impl Api {
    fn from_conn(conn: Conn, client: &str) -> Self {
        Self {
            conn: Arc::new(RwLock::new(Arc::new(conn))),
            client: client.to_owned(),
        }
    }

    /// Picks the backend at startup (see the module docs). Blocks for up
    /// to a few seconds while a daemon starts, so call it before the event
    /// loop runs.
    pub fn connect(client: &str) -> Result<Self, String> {
        let reason = if no_daemon() {
            format!("{NO_DAEMON_ENV} is set")
        } else {
            match connect_daemon(client, false).or_else(|first| {
                connect_daemon(client, true).map_err(|started| format!("{first}; {started}"))
            }) {
                Ok(conn) => return Ok(Self::from_conn(conn, client)),
                Err(reason) => reason,
            }
        };
        eprintln!("quarry: {reason}; running embedded");
        Ok(Self::from_conn(
            embedded_conn(client, format!("embedded: {reason}"))?,
            client,
        ))
    }

    /// An embedded API over `backend` (tests): its own runtime, the
    /// window's `Ui` caller.
    #[cfg(test)]
    pub fn with_backend(
        client: &str,
        build: impl FnOnce() -> Result<Arc<QuarryBackend>, String>,
    ) -> Result<Self, String> {
        let runtime = runtime("quarry-app")?;
        let backend = {
            let _entered = runtime.enter();
            build()?
        };
        Ok(Self::from_conn(
            Conn {
                backend,
                mode: BackendMode::Embedded,
                note: "embedded registry".to_owned(),
                caller: Caller::Ui {
                    client: client.to_owned(),
                },
                runtime: Arc::new(RuntimeGuard(Some(runtime))),
            },
            client,
        ))
    }

    fn current(&self) -> Arc<Conn> {
        match self.conn.read() {
            Ok(conn) => Arc::clone(&conn),
            // A writer panicked mid-swap; the old value is still whole.
            Err(poisoned) => Arc::clone(&poisoned.into_inner()),
        }
    }

    pub fn mode(&self) -> BackendMode {
        self.current().mode
    }

    /// Why this backend was chosen.
    pub fn note(&self) -> String {
        self.current().note.clone()
    }

    /// Connects to `target` on a background thread (connecting may block
    /// for seconds) and swaps every clone over to it. On error the current
    /// backend stays.
    pub fn reconnect(&self, target: Target) -> BoxFuture<'static, Result<(), String>> {
        let (tx, rx) = futures::channel::oneshot::channel();
        let client = self.client.clone();
        let spawned = std::thread::Builder::new()
            .name("quarry-reconnect".into())
            .spawn(move || {
                let conn = match target {
                    Target::Daemon { start } => connect_daemon(&client, start),
                    Target::Embedded => {
                        embedded_conn(&client, "embedded: chosen in Settings".into())
                    }
                };
                let _ = tx.send(conn);
            });
        let slot = Arc::clone(&self.conn);
        async move {
            spawned.map_err(|e| format!("cannot start a thread: {e}"))?;
            let conn = rx
                .await
                .map_err(|_| "the connection attempt stopped".to_owned())??;
            let old = match slot.write() {
                Ok(mut slot) => std::mem::replace(&mut *slot, Arc::new(conn)),
                Err(poisoned) => std::mem::replace(&mut *poisoned.into_inner(), Arc::new(conn)),
            };
            drop(old);
            Ok(())
        }
        .boxed()
    }

    /// Runs `fut` on the connection's runtime.
    fn on_runtime<T: Send + 'static>(
        conn: &Conn,
        fut: BoxFuture<'static, Result<T, ActionError>>,
    ) -> BoxFuture<'static, Result<T, ActionError>> {
        let Some(handle) = conn.runtime.handle() else {
            return futures::future::ready(Err(ActionError::internal(
                "the client runtime is gone",
            )))
            .boxed();
        };
        let task = handle.spawn(fut);
        // Keeps the runtime alive while the call runs.
        let runtime = Arc::clone(&conn.runtime);
        async move {
            let result = task
                .await
                .map_err(|e| ActionError::internal(format!("the call stopped: {e}")));
            drop(runtime);
            result?
        }
        .boxed()
    }

    /// Every registry action, sorted by id.
    pub fn specs(&self) -> BoxFuture<'static, Result<Vec<ActionSpec>, ActionError>> {
        let conn = self.current();
        Self::on_runtime(&conn, conn.backend.specs())
    }

    /// Every event from now on.
    pub fn subscribe(&self) -> BoxFuture<'static, Result<EventStream<QuarryEvent>, ActionError>> {
        let conn = self.current();
        Self::on_runtime(&conn, conn.backend.subscribe())
    }

    /// Runs `action` with a JSON input as this window's caller.
    pub fn invoke(
        &self,
        action: &str,
        input: Value,
    ) -> BoxFuture<'static, Result<Value, ActionError>> {
        let conn = self.current();
        let invocation = Invocation::new(action, input, conn.caller.clone());
        Self::on_runtime(&conn, conn.backend.invoke(invocation))
    }

    /// Runs `invocation` as given, caller included (tests stand in for an
    /// agent this way).
    #[cfg(test)]
    pub fn invoke_as(
        &self,
        invocation: Invocation,
    ) -> BoxFuture<'static, Result<Value, ActionError>> {
        let conn = self.current();
        Self::on_runtime(&conn, conn.backend.invoke(invocation))
    }

    /// Runs `action` with a typed input and decodes its output.
    pub fn call<T: DeserializeOwned + Send + 'static>(
        &self,
        action: &str,
        input: impl Serialize,
    ) -> impl Future<Output = Result<T, ActionError>> + Send + 'static {
        let call = serde_json::to_value(input).map(|input| self.invoke(action, input));
        async move {
            let output = call
                .map_err(|e| ActionError::internal(format!("cannot encode the input: {e}")))?
                .await?;
            decode(output)
        }
    }
}

/// The shell's views (the approval cards) run actions through it.
impl windlass_ui::ActionClient for Api {
    fn invoke(&self, action: &str, input: Value) -> BoxFuture<'static, Result<Value, ActionError>> {
        Api::invoke(self, action, input)
    }
}

/// Decodes an action output into its Rust type.
pub fn decode<T: DeserializeOwned>(value: Value) -> Result<T, ActionError> {
    serde_json::from_value(value)
        .map_err(|e| ActionError::internal(format!("unexpected action output: {e}")))
}

/// Whether `QUARRY_NO_DAEMON` asks for an embedded registry.
pub fn no_daemon() -> bool {
    std::env::var_os(NO_DAEMON_ENV).is_some_and(|v| !v.is_empty() && v != "0")
}

fn runtime(name: &str) -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name(name)
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the client runtime: {e}"))
}

/// Quarry's registry in this process: no default workspace (every call
/// names its own), the user's policy, secrets and audit log, and an
/// interactive approval broker, since this window answers approvals.
pub fn embedded_backend() -> Result<Arc<QuarryBackend>, String> {
    let audit = QUARRY.audit_log_path().and_then(|path| {
        quarry_core::audit::file_audit(&path)
            .inspect_err(|e| eprintln!("quarry: cannot open the audit log {}: {e}", path.display()))
            .ok()
            .map(|sink| -> Arc<dyn windlass_core::action::AuditSink> { Arc::new(sink) })
    });
    let registry = quarry_core::build(Options {
        workspace: WorkspaceHandle::none(),
        secrets: crate::secrets::secret_store(),
        known: quarry_daemon::known_workspaces(),
        policy_file: QUARRY.policy_path(),
        audit,
        approvals: Some(ApprovalBroker::interactive()),
    })
    .map_err(|e| format!("cannot build Quarry's registry: {e}"))?;
    let backend = RegistryBackend::try_tokio(registry).map_err(|e| e.to_string())?;
    Ok(Arc::new(backend))
}

fn embedded_conn(client: &str, note: String) -> Result<Conn, String> {
    let runtime = runtime("quarry-app")?;
    let backend = {
        let _entered = runtime.enter();
        embedded_backend()?
    };
    Ok(Conn {
        backend,
        mode: BackendMode::Embedded,
        note,
        caller: Caller::Ui {
            client: client.to_owned(),
        },
        runtime: Arc::new(RuntimeGuard(Some(runtime))),
    })
}

/// The `quarry` binary: next to the app's executable (a bundle or a cargo
/// target dir), else on `PATH`.
pub fn find_quarry() -> Option<PathBuf> {
    let name = "quarry";
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(name)))
        .filter(|p| p.is_file());
    sibling.or_else(|| {
        std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(name))
                .find(|p| p.is_file())
        })
    })
}

/// The daemon's socket.
pub fn socket_path() -> Result<PathBuf, String> {
    QUARRY
        .default_socket_path()
        .map_err(|e| format!("no daemon socket path: {e}"))
}

/// Connects to the daemon. With `start`, first starts it with the `quarry`
/// binary if nothing answers.
#[cfg(unix)]
fn connect_daemon(client_name: &str, start: bool) -> Result<Conn, String> {
    use windlass_cli::spawn::{SpawnOptions, spawn_daemon};
    use windlass_protocol::{Client, ClientInfo, ClientKind, connect_or_spawn_with};

    let socket = socket_path()?;
    let quarry = if start {
        Some(find_quarry().ok_or("cannot start the daemon: no `quarry` binary found")?)
    } else {
        if !socket.exists() {
            return Err(format!("no daemon at {}", socket.display()));
        }
        None
    };
    let runtime = runtime("quarry-client")?;
    let info = ClientInfo::new(client_name, ClientKind::Ui, env!("CARGO_PKG_VERSION"));
    let cli = windlass_cli::CliApp::new(QUARRY, "quarry", env!("CARGO_PKG_VERSION"))
        .with_error_prefix("quarry: ");
    let connected = runtime.block_on(async {
        tokio::time::timeout(DAEMON_START_TIMEOUT + Duration::from_secs(1), async {
            let client: Client<QuarryEvent> = match &quarry {
                Some(exe) => {
                    let options = SpawnOptions {
                        exe: Some(exe.clone()),
                        ..SpawnOptions::default()
                    };
                    connect_or_spawn_with(
                        &socket,
                        || spawn_daemon(&cli, &socket, &options).map(|_| ()),
                        DAEMON_START_TIMEOUT,
                    )
                    .await
                    .map_err(|e| e.to_string())?
                }
                None => Client::connect(&socket).await.map_err(|e| e.to_string())?,
            };
            client.initialize(info).await.map_err(|e| e.to_string())?;
            Ok::<_, String>(client)
        })
        .await
    });
    let what = if start { "started daemon" } else { "daemon" };
    let client = match connected {
        Ok(Ok(client)) => client,
        Ok(Err(e)) => return Err(format!("{what} at {} unreachable: {e}", socket.display())),
        Err(_) => return Err(format!("{what} at {} did not answer", socket.display())),
    };
    // The daemon fixes the caller from the handshake; this copy is for
    // display only.
    let caller = client.caller().unwrap_or_else(|| Caller::Ui {
        client: client_name.to_owned(),
    });
    let note = match &quarry {
        Some(exe) => format!(
            "daemon at {}, started with {}",
            socket.display(),
            exe.display()
        ),
        None => format!("daemon at {}", socket.display()),
    };
    // `QUARRY_SECRET_*` variables of the app's environment go along with
    // each call, as the CLI's do.
    let backend = windlass_cli::backend::ForwardSecretEnv::new(client, &QUARRY.secret_env_prefix());
    Ok(Conn {
        backend: Arc::new(backend),
        mode: BackendMode::Daemon,
        note,
        caller,
        runtime: Arc::new(RuntimeGuard(Some(runtime))),
    })
}

#[cfg(not(unix))]
fn connect_daemon(_client: &str, _start: bool) -> Result<Conn, String> {
    Err("the daemon transport is unix-only for now".to_owned())
}

/// A workspace root as actions take it: absolute, as a string.
pub fn root_arg(root: &Path) -> String {
    root.display().to_string()
}
