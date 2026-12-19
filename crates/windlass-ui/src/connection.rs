//! An app's handle on its backend: the per-user daemon, started on
//! demand, otherwise an embedded registry.
//!
//! Startup ([`AppConnection::connect`]), in order:
//! 1. `<PREFIX>_NO_DAEMON` set to anything but `0`: embedded.
//! 2. A daemon answers on the app's socket: use it.
//! 3. Start one with `<cli> --socket <socket> daemon start` (the product's
//!    CLI binary next to the app's executable, else on `PATH`) and wait for
//!    it.
//! 4. Fall back to the app's embedded registry ([`ConnectOptions`]'s
//!    closure; an app is a UI, so it usually answers approvals itself).
//!
//! A daemon started by another build is checked right after the handshake:
//! an outdated, idle one is replaced by the bundled CLI; a busy one is kept
//! and [`AppConnection::startup_notice`] says so. The build compared with
//! is the *CLI's* (`<cli> build-id`), not the app's: the CLI is what starts
//! the replacement, so comparing with it can't loop.
//!
//! The daemon comes first because every client shares it: an agent's call
//! through `<cli> mcp` raises its approval card in the app's window.
//!
//! Every call returns a `'static` future any executor can await, so views
//! await them from GPUI's `cx.spawn`. Clones share one connection: after
//! [`AppConnection::reconnect`], every view talks to the new backend.

use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use futures::future::{BoxFuture, FutureExt as _};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::sync::watch;
use windlass_core::action::{
    ActionError, ActionSpec, Caller, CancellationToken, Invocation, Job, JobId,
};
use windlass_protocol::{AppIdentity, Backend, EventStream, WireEvent};

use crate::runtime::ClientRuntime;
pub use crate::status::BackendMode;

/// A shared backend of events `E`.
pub type DynBackend<E> = Arc<dyn Backend<Event = E>>;

/// Builds the app's embedded backend (startup fallback, or a switch from
/// Settings).
pub type EmbeddedFn<E> = Arc<dyn Fn() -> Result<DynBackend<E>, String> + Send + Sync>;

/// How serious a [`AppConnection::startup_notice`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    Info,
    Warning,
}

/// Where [`AppConnection::reconnect`] goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// The daemon on the default socket; with `start`, start it first.
    Daemon { start: bool },
    /// The embedded backend, saying why.
    Embedded { reason: String },
}

/// What an app's connection is made of: its identity, its CLI and its
/// embedded backend.
pub struct ConnectOptions<E> {
    /// The product: socket, environment prefix, names.
    pub identity: AppIdentity,
    /// The CLI binary that starts the daemon and reports its build
    /// (`notes`).
    pub cli: &'static str,
    /// The app's version, sent in the handshake.
    pub version: &'static str,
    /// The embedded backend.
    pub embedded: EmbeddedFn<E>,
    /// Send this process's `<PREFIX>_SECRET_*` variables with every daemon
    /// call, as the CLI does.
    pub forward_secret_env: bool,
    /// How long a running daemon's socket and handshake may take.
    pub connect_timeout: Duration,
    /// How long the app waits for a daemon it started.
    pub start_timeout: Duration,
    /// How long each step of replacing an outdated daemon may take.
    pub restart_timeout: Duration,
}

impl<E> fmt::Debug for ConnectOptions<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectOptions")
            .field("identity", &self.identity.name)
            .field("cli", &self.cli)
            .field("forward_secret_env", &self.forward_secret_env)
            .finish_non_exhaustive()
    }
}

impl<E: WireEvent> ConnectOptions<E> {
    /// Options with the default timeouts (0.8 s to connect, 6 s to start or
    /// restart a daemon) and no secret forwarding.
    pub fn new(
        identity: AppIdentity,
        cli: &'static str,
        version: &'static str,
        embedded: impl Fn() -> Result<DynBackend<E>, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            identity,
            cli,
            version,
            embedded: Arc::new(embedded),
            forward_secret_env: false,
            connect_timeout: Duration::from_millis(800),
            start_timeout: Duration::from_secs(6),
            restart_timeout: Duration::from_secs(6),
        }
    }

    /// Forward `<PREFIX>_SECRET_*` variables with daemon calls.
    #[must_use]
    pub fn forward_secret_env(mut self) -> Self {
        self.forward_secret_env = true;
        self
    }

    /// `<PREFIX>_NO_DAEMON`.
    pub fn no_daemon_env(&self) -> String {
        self.identity.env_var("NO_DAEMON")
    }

    /// Whether `<PREFIX>_NO_DAEMON` asks for the embedded backend.
    pub fn no_daemon(&self) -> bool {
        std::env::var_os(self.no_daemon_env()).is_some_and(|v| !v.is_empty() && v != "0")
    }

    /// The CLI binary: next to the app's executable (an app bundle or a
    /// cargo target dir), else on `PATH`.
    pub fn find_cli(&self) -> Option<PathBuf> {
        find_binary(self.cli)
    }

    /// The daemon's socket.
    pub fn socket_path(&self) -> Result<PathBuf, String> {
        self.identity
            .default_socket_path()
            .map_err(|e| format!("no daemon socket path: {e}"))
    }
}

/// `name` next to the running executable, else on `PATH`.
pub fn find_binary(name: &str) -> Option<PathBuf> {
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

/// A daemon connection and what to tell the user about it.
type Connected<E> = (Conn<E>, Option<(Notice, String)>);

/// One connection: the backend and how it was chosen.
struct Conn<E> {
    backend: DynBackend<E>,
    mode: BackendMode,
    /// How the backend was chosen (the status bar's tooltip).
    note: String,
    caller: Caller,
    /// Keeps the daemon client's runtime alive (daemon mode only).
    _runtime: Option<Arc<ClientRuntime>>,
}

/// What every clone shares: the current connection, which
/// [`AppConnection::reconnect`] swaps, and a counter that moves on every
/// swap.
struct Shared<E> {
    conn: RwLock<Arc<Conn<E>>>,
    generation: watch::Sender<u64>,
    /// Bumped by every reconnect; a result whose number is no longer the
    /// latest was superseded and is dropped.
    requested: AtomicU64,
}

/// A cloneable handle on the backend, plus the caller every invocation
/// from this window runs as (see the module docs).
pub struct AppConnection<E> {
    shared: Arc<Shared<E>>,
    options: Arc<ConnectOptions<E>>,
    /// The client name the daemon handshake uses.
    client: String,
    /// Something to tell the user once the window opens.
    startup_notice: Option<(Notice, String)>,
}

impl<E> Clone for AppConnection<E> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            options: Arc::clone(&self.options),
            client: self.client.clone(),
            startup_notice: self.startup_notice.clone(),
        }
    }
}

impl<E> fmt::Debug for AppConnection<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let conn = self.conn();
        f.debug_struct("AppConnection")
            .field("mode", &conn.mode)
            .field("caller", &conn.caller)
            .finish_non_exhaustive()
    }
}

impl<E> AppConnection<E> {
    fn conn(&self) -> Arc<Conn<E>> {
        match self.shared.conn.read() {
            Ok(conn) => Arc::clone(&conn),
            // A writer panicked mid-swap; the old value is still whole.
            Err(poisoned) => Arc::clone(&poisoned.into_inner()),
        }
    }
}

impl<E: WireEvent> AppConnection<E> {
    fn from_conn(
        conn: Conn<E>,
        options: Arc<ConnectOptions<E>>,
        client: String,
        startup_notice: Option<(Notice, String)>,
    ) -> Self {
        let (generation, _) = watch::channel(0);
        Self {
            shared: Arc::new(Shared {
                conn: RwLock::new(Arc::new(conn)),
                generation,
                requested: AtomicU64::new(0),
            }),
            options,
            client,
            startup_notice,
        }
    }

    /// Picks the backend at startup (see the module docs). Blocks for up
    /// to a few seconds while a daemon starts, so call it before the event
    /// loop runs. Fails only if the embedded backend can't be built either.
    pub fn connect(options: ConnectOptions<E>, client: &str) -> Result<Self, String> {
        let options = Arc::new(options);
        let reason = if options.no_daemon() {
            format!("{} is set", options.no_daemon_env())
        } else {
            match connect_daemon(&options, client, false) {
                Ok((conn, notice)) => {
                    return Ok(Self::from_conn(conn, options, client.to_owned(), notice));
                }
                Err(first) => match connect_daemon(&options, client, true) {
                    Ok((conn, notice)) => {
                        return Ok(Self::from_conn(conn, options, client.to_owned(), notice));
                    }
                    Err(started) => format!("{first}; {started}"),
                },
            }
        };
        eprintln!("{}: {reason}; running embedded", options.identity.name);
        let conn = embedded_conn(&options, client, format!("embedded: {reason}"))?;
        Ok(Self::from_conn(conn, options, client.to_owned(), None))
    }

    /// An embedded connection over `backend` (tests), as the window's `Ui`
    /// caller.
    pub fn with_backend(
        options: ConnectOptions<E>,
        backend: DynBackend<E>,
        client: impl Into<String>,
        note: impl Into<String>,
    ) -> Self {
        let client = client.into();
        let conn = backend_conn(backend, &client, note.into());
        Self::from_conn(conn, Arc::new(options), client, None)
    }

    /// The options this connection was made with.
    pub fn options(&self) -> &ConnectOptions<E> {
        &self.options
    }

    pub fn mode(&self) -> BackendMode {
        self.conn().mode
    }

    /// Why this backend was chosen.
    pub fn note(&self) -> String {
        self.conn().note.clone()
    }

    /// The caller this window's invocations run as.
    pub fn caller(&self) -> Caller {
        self.conn().caller.clone()
    }

    /// The current backend.
    pub fn backend(&self) -> DynBackend<E> {
        Arc::clone(&self.conn().backend)
    }

    /// A message for the user from startup, shown once the window opens.
    pub fn startup_notice(&self) -> Option<(Notice, &str)> {
        self.startup_notice
            .as_ref()
            .map(|(kind, message)| (*kind, message.as_str()))
    }

    /// Resolves once the backend is swapped by a later
    /// [`reconnect`](Self::reconnect).
    pub fn changed(&self) -> BoxFuture<'static, ()> {
        let mut rx = self.shared.generation.subscribe();
        async move {
            // An error means the sender is gone: no swap will ever come.
            if rx.changed().await.is_err() {
                futures::future::pending::<()>().await;
            }
        }
        .boxed()
    }

    /// Swaps in another in-process backend (tests of the reconnect path).
    pub fn replace_backend(&self, backend: DynBackend<E>, note: &str) {
        swap(
            &self.shared,
            backend_conn(backend, &self.client, note.to_owned()),
        );
    }

    /// Connects to `target` on a background thread (connecting may block
    /// for seconds) and swaps every clone over to it. On error the current
    /// backend stays; a later reconnect wins, whichever finishes first.
    pub fn reconnect(&self, target: Target) -> BoxFuture<'static, Result<(), String>> {
        let seq = self.shared.requested.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = futures::channel::oneshot::channel();
        let client = self.client.clone();
        let options = Arc::clone(&self.options);
        let spawned = std::thread::Builder::new()
            .name(format!("{}-reconnect", self.options.identity.name))
            .spawn(move || {
                let conn = match target {
                    Target::Daemon { start } => {
                        connect_daemon(&options, &client, start).map(|(c, _)| c)
                    }
                    Target::Embedded { reason } => {
                        embedded_conn(&options, &client, format!("embedded: {reason}"))
                    }
                };
                let _ = tx.send(conn);
            });
        let shared = Arc::clone(&self.shared);
        async move {
            spawned.map_err(|e| format!("cannot start a thread: {e}"))?;
            let conn = rx
                .await
                .map_err(|_| "the connection attempt stopped".to_owned())??;
            if shared.requested.load(Ordering::SeqCst) != seq {
                return Ok(());
            }
            swap(&shared, conn);
            Ok(())
        }
        .boxed()
    }

    /// Every registry action, sorted by id.
    pub fn specs(&self) -> BoxFuture<'static, Result<Vec<ActionSpec>, ActionError>> {
        self.conn().backend.specs()
    }

    /// Every event from now on.
    pub fn subscribe(&self) -> BoxFuture<'static, Result<EventStream<E>, ActionError>> {
        self.conn().backend.subscribe()
    }

    /// Runs `action` with a JSON input as this window's caller.
    pub fn invoke(
        &self,
        action: &str,
        input: Value,
    ) -> BoxFuture<'static, Result<Value, ActionError>> {
        self.invoke_cancellable(action, input, CancellationToken::new())
    }

    /// Runs `action`; cancelling `cancel` ends it with a `cancelled` error.
    pub fn invoke_cancellable(
        &self,
        action: &str,
        input: Value,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<Value, ActionError>> {
        let conn = self.conn();
        let invocation = Invocation::new(action, input, conn.caller.clone()).with_cancel(cancel);
        conn.backend.invoke(invocation)
    }

    /// Runs `invocation` as given, caller included (tests stand in for an
    /// agent this way; a daemon ignores the claim).
    pub fn invoke_as(
        &self,
        invocation: Invocation,
    ) -> BoxFuture<'static, Result<Value, ActionError>> {
        self.conn().backend.invoke(invocation)
    }

    /// Runs `action` with a typed input and decodes its output.
    pub fn call<T: DeserializeOwned + Send + 'static>(
        &self,
        action: &str,
        input: impl Serialize,
    ) -> BoxFuture<'static, Result<T, ActionError>> {
        let call = serde_json::to_value(input).map(|input| self.invoke(action, input));
        async move {
            let output = call
                .map_err(|e| ActionError::internal(format!("cannot encode the input: {e}")))?
                .await?;
            decode(output)
        }
        .boxed()
    }

    /// Starts `action` as a background job: it outlives this call and, on
    /// the daemon, the window.
    pub fn spawn_job(
        &self,
        action: &str,
        input: Value,
    ) -> BoxFuture<'static, Result<JobId, ActionError>> {
        let conn = self.conn();
        let invocation = Invocation::new(action, input, conn.caller.clone());
        conn.backend.spawn_job(invocation)
    }

    /// A snapshot of a job, with its result once finished.
    pub fn job(&self, id: JobId) -> BoxFuture<'static, Result<Option<Job>, ActionError>> {
        self.conn().backend.job(id)
    }

    /// Asks a job to stop.
    pub fn cancel_job(&self, id: JobId) -> BoxFuture<'static, Result<bool, ActionError>> {
        self.conn().backend.cancel_job(id)
    }
}

/// The shell's views (the approval cards) run actions through it.
impl<E: WireEvent> crate::ActionClient for AppConnection<E> {
    fn invoke(&self, action: &str, input: Value) -> BoxFuture<'static, Result<Value, ActionError>> {
        AppConnection::invoke(self, action, input)
    }
}

/// Decodes an action output into its Rust type.
pub fn decode<T: DeserializeOwned>(value: Value) -> Result<T, ActionError> {
    serde_json::from_value(value)
        .map_err(|e| ActionError::internal(format!("unexpected action output: {e}")))
}

/// Makes `conn` the current connection of every clone. The old backend
/// (and its runtime) goes once in-flight calls holding it finish.
fn swap<E>(shared: &Shared<E>, conn: Conn<E>) {
    let old = match shared.conn.write() {
        Ok(mut slot) => std::mem::replace(&mut *slot, Arc::new(conn)),
        Err(poisoned) => std::mem::replace(&mut *poisoned.into_inner(), Arc::new(conn)),
    };
    shared.generation.send_modify(|g| *g += 1);
    drop(old);
}

fn backend_conn<E>(backend: DynBackend<E>, client: &str, note: String) -> Conn<E> {
    Conn {
        backend,
        mode: BackendMode::Embedded,
        note,
        caller: Caller::Ui {
            client: client.to_owned(),
        },
        _runtime: None,
    }
}

fn embedded_conn<E>(
    options: &ConnectOptions<E>,
    client: &str,
    note: String,
) -> Result<Conn<E>, String> {
    Ok(backend_conn((options.embedded)()?, client, note))
}

/// Connects to the daemon. With `start`, first runs `<cli> daemon start` in
/// the background and waits for the socket; then replaces an outdated,
/// idle daemon with the CLI's build.
#[cfg(unix)]
fn connect_daemon<E: WireEvent>(
    options: &ConnectOptions<E>,
    client_name: &str,
    start: bool,
) -> Result<Connected<E>, String> {
    use windlass_protocol::{
        Client, ClientInfo, ClientKind, connect_or_spawn_with, replace_if_outdated,
    };

    let path = options.socket_path()?;
    let cli =
        if start {
            Some(options.find_cli().ok_or_else(|| {
                format!("cannot start the daemon: no `{}` binary found", options.cli)
            })?)
        } else {
            if !path.exists() {
                return Err(format!("no daemon at {}", path.display()));
            }
            None
        };
    // The client's reader and writer tasks need a tokio runtime; one small
    // worker is plenty for a single connection.
    let runtime = ClientRuntime::new(&format!("{}-client", options.identity.name), 1)?;
    let info = ClientInfo::new(client_name, ClientKind::Ui, options.version);
    let budget = if start {
        options.start_timeout
    } else {
        options.connect_timeout
    };
    let connected = runtime
        .block_on(async {
            tokio::time::timeout(budget + options.connect_timeout, async {
                let client: Client<E> = match &cli {
                    Some(exe) => connect_or_spawn_with(
                        &path,
                        || spawn_daemon(exe, &path, options.identity.name),
                        budget,
                    )
                    .await
                    .map_err(|e| e.to_string())?,
                    None => Client::connect(&path).await.map_err(|e| e.to_string())?,
                };
                let init = client
                    .initialize(info.clone())
                    .await
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>((client, init))
            })
            .await
        })
        .ok_or("the client runtime is gone")?;
    let what = if start { "started daemon" } else { "daemon" };
    let (client, init) = match connected {
        Ok(Ok(connected)) => connected,
        Ok(Err(e)) => return Err(format!("{what} at {} unreachable: {e}", path.display())),
        Err(_) => return Err(format!("{what} at {} did not answer", path.display())),
    };
    // Replacing a daemon needs the CLI to start, and its identity as that
    // binary reports it (so a restart lands on the build compared with and
    // can't loop); without them, keep the daemon.
    let sibling = options
        .find_cli()
        .and_then(|exe| cli_build(&exe).map(|build| (exe, build)));
    let (client, startup_notice) = match sibling {
        Some((exe, local)) => {
            let checked = runtime
                .block_on(replace_if_outdated(
                    client,
                    init,
                    &path,
                    &local,
                    info,
                    || spawn_daemon(&exe, &path, options.identity.name),
                    options.restart_timeout,
                ))
                .ok_or("the client runtime is gone")?;
            match checked {
                Ok(checked) => {
                    let notice =
                        upgrade_notice(options.cli, &checked.outcome, &checked.init, &local);
                    if let Some((_, message)) = &notice {
                        eprintln!("{}: {message}", options.identity.name);
                    }
                    (checked.client, notice)
                }
                Err(e) => return Err(format!("cannot restart the outdated daemon: {e}")),
            }
        }
        None => (client, None),
    };
    // The daemon fixes the caller from the handshake; this copy is only for
    // display, the daemon ignores what an invocation claims.
    let caller = client.caller().unwrap_or_else(|| Caller::Ui {
        client: client_name.to_owned(),
    });
    let note = match &cli {
        Some(exe) => format!(
            "daemon at {}, started with {} daemon start",
            path.display(),
            exe.display()
        ),
        None => format!("daemon at {}", path.display()),
    };
    let backend: DynBackend<E> = if options.forward_secret_env {
        Arc::new(windlass_cli::backend::ForwardSecretEnv::new(
            client,
            &options.identity.secret_env_prefix(),
        ))
    } else {
        Arc::new(client)
    };
    let conn = Conn {
        backend,
        mode: BackendMode::Daemon,
        note,
        caller,
        _runtime: Some(Arc::new(runtime)),
    };
    Ok((conn, startup_notice))
}

#[cfg(not(unix))]
fn connect_daemon<E: WireEvent>(
    _options: &ConnectOptions<E>,
    _client: &str,
    _start: bool,
) -> Result<Connected<E>, String> {
    Err("the daemon transport is unix-only for now".to_owned())
}

/// `<cli> build-id`: the CLI's own build identity. `None` if it can't say
/// (an older CLI without the command).
pub fn cli_build(exe: &Path) -> Option<windlass_protocol::BuildInfo> {
    let output = std::process::Command::new(exe)
        .arg("build-id")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

/// What to tell the user about the daemon's build, if anything.
pub fn upgrade_notice(
    cli: &str,
    outcome: &windlass_protocol::Outcome,
    init: &windlass_protocol::InitializeResult,
    local: &windlass_protocol::BuildInfo,
) -> Option<(Notice, String)> {
    use windlass_protocol::{Freshness, Outcome};
    let daemon = &init.server;
    match outcome {
        Outcome::Current => None,
        Outcome::Restarted { was } => Some((
            Notice::Info,
            format!(
                "Restarted the daemon after an update (was {}, now {})",
                was.label(),
                daemon.label()
            ),
        )),
        Outcome::Busy { busy } => Some((
            Notice::Warning,
            format!(
                "Restart the daemon to finish updating: it runs {} (this app ships {}) and is \
                 busy ({}). Once it is idle, run `{cli} daemon stop` and reopen the app.",
                daemon.label(),
                local.label(),
                busy.join(", ")
            ),
        )),
        Outcome::NotOlder(Freshness::Newer) => Some((
            Notice::Warning,
            format!(
                "The daemon ({}) is newer than this app ({}); update the app.",
                daemon.label(),
                local.label()
            ),
        )),
        Outcome::NotOlder(_) => Some((
            Notice::Warning,
            format!(
                "The daemon runs another build ({}) than this app ({}).",
                daemon.label(),
                local.label()
            ),
        )),
    }
}

/// Runs `<cli> --socket <socket> daemon start` without waiting for it; the
/// caller polls the socket. A thread reaps the child so it never lingers as
/// a zombie.
#[cfg(unix)]
fn spawn_daemon(exe: &Path, socket: &Path, name: &str) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};

    let mut child = Command::new(exe)
        .arg("--socket")
        .arg(socket)
        .args(["daemon", "start"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Its own process group: a Ctrl-C in the terminal that started the
        // app must not reach it.
        .process_group(0)
        .spawn()?;
    std::thread::Builder::new()
        .name(format!("{name}-daemon-start"))
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(())
}
