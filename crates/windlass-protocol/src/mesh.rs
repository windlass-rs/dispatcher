//! The app mesh (ARCHITECTURE.md §2b, "App mesh"): how Windlass apps on one
//! computer find each other. Each app keeps its own daemon, socket and
//! keychain items; there is no shared process, only a convention:
//!
//! - **Discovery.** A running daemon that opts in writes one
//!   [`AppEntry`] to `<windlass home>/apps/<name>.json` ([`register`]) and
//!   removes it when it exits cleanly ([`Registration`]'s drop). Readers
//!   ([`discover`]) ignore, and delete, entries whose process is gone or
//!   whose socket doesn't answer.
//! - **The windlass home** ([`home`]): `$WINDLASS_HOME` if set, else the
//!   per-user state directory plus `windlass` (`$XDG_STATE_HOME/windlass`,
//!   `~/.local/state/windlass` on Linux; `~/Library/Application
//!   Support/windlass` on macOS, which has no state directory).
//! - **Connecting** ([`connect`], [`connect_entry`]): to a discovered app's
//!   daemon, checking in the handshake that it is the app asked for.
//!   [`Client::call`](crate::Client::call) then calls its actions with
//!   typed inputs and outputs. A call made by another app
//!   ([`ClientKind::App`]) runs as `Caller::Mcp { client: "app:<name>" }`
//!   in the callee, so its policy, approvals and audit apply as to any
//!   agent.
//!
//! Everything here is opt-in: an app that never registers is invisible to
//! the mesh, and nothing in the protocol depends on it.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::identity::AppIdentity;
use crate::wire::PROTOCOL_VERSION;

/// The variable that overrides the windlass home ([`home`]).
pub const HOME_ENV: &str = "WINDLASS_HOME";

/// The windlass home's directory name inside the per-user state directory.
pub const HOME_DIR: &str = "windlass";

/// The directory of discovery entries inside the windlass home.
pub const APPS_DIR: &str = "apps";

/// The [`AppEntry::format`] this build writes and reads.
pub const ENTRY_FORMAT: u32 = 1;

/// Whether `$WINDLASS_HOME` is set (and not empty): the mesh was pointed
/// somewhere on purpose, as tests and private setups do.
pub fn home_is_explicit() -> bool {
    std::env::var_os(HOME_ENV).is_some_and(|v| !v.is_empty())
}

/// The windlass home: `$WINDLASS_HOME`, else the per-user state directory
/// (else the local data directory) plus `windlass`. `None` when the OS has
/// neither.
pub fn home() -> Option<PathBuf> {
    home_from(
        std::env::var_os(HOME_ENV).map(PathBuf::from),
        dirs::state_dir().or_else(dirs::data_local_dir),
    )
}

/// [`home`] from given values: the variable, then the state directory.
pub fn home_from(explicit: Option<PathBuf>, state_dir: Option<PathBuf>) -> Option<PathBuf> {
    explicit
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| state_dir.map(|d| d.join(HOME_DIR)))
}

/// The discovery directory: `<windlass home>/apps`.
pub fn apps_dir() -> Option<PathBuf> {
    home().map(|h| h.join(APPS_DIR))
}

/// Whether `name` can name an app in the mesh: lowercase ASCII letters,
/// digits and `-`, starting with a letter, at most 64 bytes. Mesh tool
/// names (`<app>.<tool>`) and approval ids (`<app>:<id>`) rely on it.
pub fn valid_app_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some('a'..='z'))
        && name.len() <= 64
        && chars.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '-'))
}

/// One running app, as its daemon advertises it: the contents of
/// `<windlass home>/apps/<name>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppEntry {
    /// [`ENTRY_FORMAT`]. Readers skip entries of a format they don't know.
    pub format: u32,
    /// The app's machine name ([`AppIdentity::name`]), also the file's
    /// stem.
    pub name: String,
    /// The name people read ([`AppIdentity::display_name`]).
    pub display_name: String,
    /// The app's version.
    pub version: String,
    /// The daemon protocol version it speaks ([`PROTOCOL_VERSION`]).
    pub protocol_version: u32,
    /// The daemon's socket.
    pub socket: PathBuf,
    /// The daemon's process id.
    pub pid: u32,
    /// When the daemon started, in milliseconds since the Unix epoch.
    pub started_ms: u64,
    /// The daemon's executable, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<PathBuf>,
    /// The command (program and arguments) that serves the app's MCP tools
    /// on stdio against this daemon, if it has one: what `windlass mcp`
    /// runs, so the app's own tool groups, hidden tools and instructions
    /// apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<Vec<String>>,
}

impl AppEntry {
    /// The entry of `identity`'s daemon on `socket`, run by this process
    /// now.
    pub fn new(identity: &AppIdentity, socket: impl Into<PathBuf>) -> Self {
        Self {
            format: ENTRY_FORMAT,
            name: identity.name.to_owned(),
            display_name: identity.display_name.to_owned(),
            version: identity.version.to_owned(),
            protocol_version: PROTOCOL_VERSION,
            socket: socket.into(),
            pid: std::process::id(),
            started_ms: now_ms(),
            exe: None,
            mcp: None,
        }
    }

    /// See [`exe`](Self::exe).
    #[must_use]
    pub fn with_exe(mut self, exe: Option<PathBuf>) -> Self {
        self.exe = exe;
        self
    }

    /// See [`mcp`](Self::mcp).
    #[must_use]
    pub fn with_mcp(mut self, command: Option<Vec<String>>) -> Self {
        self.mcp = command.filter(|c| !c.is_empty());
        self
    }
}

/// Milliseconds since the Unix epoch.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// The entry file of app `name` in `dir`.
pub fn entry_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.json"))
}

/// A written discovery entry. Dropping it removes the file, unless another
/// daemon has rewritten it since (the file names another pid).
#[derive(Debug)]
pub struct Registration {
    path: PathBuf,
    pid: u32,
}

impl Registration {
    /// The entry's file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        remove_if_owned(&self.path, self.pid);
    }
}

/// Removes `path` if it is an entry of process `pid` (or unreadable).
fn remove_if_owned(path: &Path, pid: u32) -> bool {
    let owned = match fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<AppEntry>(&bytes).map_or(true, |e| e.pid == pid),
        Err(_) => return false,
    };
    owned && fs::remove_file(path).is_ok()
}

/// Writes `entry` into the discovery directory ([`apps_dir`]).
pub fn register(entry: &AppEntry) -> io::Result<Registration> {
    let dir = apps_dir().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "no state directory for the windlass home",
        )
    })?;
    register_in(&dir, entry)
}

/// Writes `entry` into `dir` (created, mode 0700 on Unix), atomically: a
/// reader sees the old entry or the new one, never half of one. The file
/// is mode 0600: it names a socket only this user may reach.
pub fn register_in(dir: &Path, entry: &AppEntry) -> io::Result<Registration> {
    if !valid_app_name(&entry.name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{:?} is not a valid app name for the mesh", entry.name),
        ));
    }
    create_private_dir(dir)?;
    let path = entry_path(dir, &entry.name);
    let tmp = dir.join(format!(".{}.{}.tmp", entry.name, entry.pid));
    let text = serde_json::to_vec_pretty(entry).map_err(io::Error::other)?;
    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp)?;
        file.write_all(&text)?;
        file.write_all(b"\n")?;
    }
    if let Err(e) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(Registration {
        path,
        pid: entry.pid,
    })
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Every live app in the discovery directory ([`apps_dir`]), sorted by
/// name; see [`discover_in`].
pub fn discover() -> Vec<AppEntry> {
    apps_dir().map(|dir| discover_in(&dir)).unwrap_or_default()
}

/// Every live app in `dir`, sorted by name. An entry whose process is gone
/// or whose socket doesn't answer is stale: it is skipped and its file
/// removed. Files that aren't entries of a known format are skipped.
pub fn discover_in(dir: &Path) -> Vec<AppEntry> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for item in read.flatten() {
        let path = item.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(entry) = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<AppEntry>(&bytes).ok())
        else {
            continue;
        };
        if entry.format != ENTRY_FORMAT
            || !valid_app_name(&entry.name)
            || path.file_stem().and_then(|s| s.to_str()) != Some(entry.name.as_str())
        {
            continue;
        }
        if is_live(&entry) {
            entries.push(entry);
        } else {
            remove_if_owned(&path, entry.pid);
        }
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries
}

/// The live entry of app `name`, if any ([`discover`]).
pub fn find(name: &str) -> Option<AppEntry> {
    apps_dir().and_then(|dir| find_in(&dir, name))
}

/// The live entry of app `name` in `dir`, if any ([`discover_in`]).
pub fn find_in(dir: &Path, name: &str) -> Option<AppEntry> {
    discover_in(dir).into_iter().find(|e| e.name == name)
}

/// App `name`'s entry in the discovery directory as written, without
/// checking that it is live; `None` when there is none (or it isn't a valid
/// entry of a known format).
pub fn entry(name: &str) -> Option<AppEntry> {
    let dir = apps_dir()?;
    entry_in(&dir, name)
}

/// [`entry`] in `dir`.
pub fn entry_in(dir: &Path, name: &str) -> Option<AppEntry> {
    if !valid_app_name(name) {
        return None;
    }
    let bytes = fs::read(entry_path(dir, name)).ok()?;
    serde_json::from_slice::<AppEntry>(&bytes)
        .ok()
        .filter(|e| e.format == ENTRY_FORMAT && e.name == name)
}

/// Whether the entry's daemon still runs: its process exists and its socket
/// accepts a connection.
pub fn is_live(entry: &AppEntry) -> bool {
    process_exists(entry.pid) && socket_answers(&entry.socket)
}

#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    use nix::errno::Errno;
    use nix::sys::signal::kill;
    use nix::unistd::Pid;
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    if raw <= 0 {
        return false;
    }
    // Signal 0 checks without sending; EPERM means it exists (another user).
    matches!(kill(Pid::from_raw(raw), None), Ok(()) | Err(Errno::EPERM))
}

#[cfg(not(unix))]
fn process_exists(_pid: u32) -> bool {
    true
}

#[cfg(unix)]
fn socket_answers(socket: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(socket).is_ok()
}

#[cfg(not(unix))]
fn socket_answers(_socket: &Path) -> bool {
    false
}

#[cfg(unix)]
pub use connect::{MeshError, connect, connect_entry, connect_from};
#[cfg(unix)]
pub use link::{Link, LinkError};

#[cfg(unix)]
mod connect {
    use std::path::PathBuf;

    use serde_json::Value;

    use super::{AppEntry, find};
    use crate::client::{Client, ClientError};
    use crate::identity::AppIdentity;
    use crate::wire::{ClientInfo, ClientKind, InitializeResult, PROTOCOL_VERSION};

    /// Why [`connect`] failed.
    #[derive(Debug, thiserror::Error)]
    pub enum MeshError {
        /// No live discovery entry names the app: it isn't running, or it
        /// doesn't advertise itself.
        #[error("no running app named {0:?} in the windlass mesh")]
        NotRunning(String),
        /// The connection or the handshake failed.
        #[error(transparent)]
        Client(#[from] ClientError),
        /// The daemon on the entry's socket isn't the app the entry names.
        #[error(
            "the daemon on {} is {found:?}, not {expected:?}",
            socket.display()
        )]
        WrongApp {
            expected: String,
            found: String,
            socket: PathBuf,
        },
        /// The daemon speaks another protocol version.
        #[error("{app} speaks protocol version {found}, this build {PROTOCOL_VERSION}")]
        Protocol { app: String, found: u32 },
    }

    /// Connects to the running app `name` as app `from` (a cross-app call:
    /// [`ClientKind::App`], so `from`'s calls go through `name`'s policy
    /// as `Caller::Mcp { client: "app:<from>" }`).
    pub async fn connect(name: &str, from: &AppIdentity) -> Result<Client<Value>, MeshError> {
        let info = ClientInfo::new(from.name, ClientKind::App, from.version);
        connect_from(name, info).await
    }

    /// Connects to the running app `name` as `client`.
    pub async fn connect_from(name: &str, client: ClientInfo) -> Result<Client<Value>, MeshError> {
        let entry = find(name).ok_or_else(|| MeshError::NotRunning(name.to_owned()))?;
        connect_entry(&entry, client).await.map(|(c, _)| c)
    }

    /// Connects to `entry`'s daemon as `client` and checks the handshake:
    /// the server must be the app the entry names, on this protocol
    /// version.
    pub async fn connect_entry(
        entry: &AppEntry,
        client: ClientInfo,
    ) -> Result<(Client<Value>, InitializeResult), MeshError> {
        let connection = Client::<Value>::connect(&entry.socket).await?;
        let init = connection.initialize(client).await?;
        if init.server.name != entry.name {
            return Err(MeshError::WrongApp {
                expected: entry.name.clone(),
                found: init.server.name,
                socket: entry.socket.clone(),
            });
        }
        if init.protocol_version != PROTOCOL_VERSION {
            return Err(MeshError::Protocol {
                app: entry.name.clone(),
                found: init.protocol_version,
            });
        }
        Ok((connection, init))
    }
}

#[cfg(unix)]
mod link {
    use std::fmt;
    use std::path::PathBuf;

    use serde_json::{Value, json};
    use tokio::sync::Mutex;
    use windlass_core::action::ActionError;

    use super::{AppEntry, MeshError, connect_entry, find, find_in};
    use crate::client::{Client, ClientError};
    use crate::identity::AppIdentity;
    use crate::remote::RemoteAction;
    use crate::wire::{ClientInfo, ClientKind, error_codes, is_connection_error, is_retryable};

    /// Why a [`Link`] call failed.
    #[derive(Debug, thiserror::Error)]
    pub enum LinkError {
        /// No live discovery entry names the app: it isn't running, isn't
        /// installed, or doesn't advertise itself.
        #[error("{app} isn't running (no live entry for it in the windlass mesh)")]
        NotRunning { app: String },
        /// Connecting or the handshake failed (a refused app handshake
        /// included, when the link has no fallback).
        #[error("cannot reach {app}: {source}")]
        Connect {
            app: String,
            #[source]
            source: Box<MeshError>,
        },
        /// The call reached the app and failed there (its policy's denial
        /// included), or its connection broke while the call ran.
        #[error(transparent)]
        Action(ActionError),
    }

    impl LinkError {
        /// The error as an [`ActionError`] for a handler to return:
        /// `unavailable`-like failures (not running, unreachable) become
        /// `failed` with `details.mesh` = `{ app, state }`
        /// (`not_running`, `unreachable`); an action error passes through.
        pub fn into_action_error(self) -> ActionError {
            match self {
                Self::NotRunning { ref app } => {
                    let app = app.clone();
                    ActionError::failed(self.to_string())
                        .with_details(json!({ "mesh": { "app": app, "state": "not_running" } }))
                }
                Self::Connect { ref app, .. } => {
                    let app = app.clone();
                    ActionError::failed(self.to_string())
                        .with_details(json!({ "mesh": { "app": app, "state": "unreachable" } }))
                }
                Self::Action(e) => e,
            }
        }
    }

    /// A typed, cached connection from this app to another app on the mesh:
    /// connects on first use, keeps the connection for later calls, and
    /// reconnects when it breaks. Calls run in the callee as
    /// `Caller::Mcp { client: "app:<from>" }` (a [`ClientKind::App`]
    /// connection), through the callee's own policy, approvals and audit;
    /// nothing about this app's own caller is passed on, so a caller of
    /// this app gets no more from the callee than this app may have.
    ///
    /// A process that isn't its app's advertised daemon (an in-process copy
    /// run by a CLI, say) is refused as `app:<from>`. With
    /// [`unverified_as`](Self::unverified_as) it then connects as that
    /// other client instead (use a [`ClientKind::Other`] one: it runs as the
    /// least trusted caller, `mcp:other:<name>`); without, the call fails.
    pub struct Link {
        app: String,
        from: ClientInfo,
        unverified: Option<ClientInfo>,
        dir: Option<PathBuf>,
        client: Mutex<Option<Client<Value>>>,
    }

    impl fmt::Debug for Link {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("Link")
                .field("app", &self.app)
                .field("from", &self.from.name)
                .field("dir", &self.dir)
                .finish_non_exhaustive()
        }
    }

    impl Link {
        /// A link to app `app`, calling as `from` (its daemon).
        pub fn new(app: impl Into<String>, from: &AppIdentity) -> Self {
            Self {
                app: app.into(),
                from: ClientInfo::new(from.name, ClientKind::App, from.version),
                unverified: None,
                dir: None,
                client: Mutex::new(None),
            }
        }

        /// Finds the app in `dir` instead of the windlass home's
        /// discovery directory.
        #[must_use]
        pub fn in_dir(mut self, dir: impl Into<PathBuf>) -> Self {
            self.dir = Some(dir.into());
            self
        }

        /// Connects as `client` when the app refuses this process as
        /// `app:<from>` (it isn't the advertised daemon); see [`Link`].
        #[must_use]
        pub fn unverified_as(mut self, client: ClientInfo) -> Self {
            self.unverified = Some(client);
            self
        }

        /// The app this link calls.
        pub fn app(&self) -> &str {
            &self.app
        }

        /// The app's live discovery entry, if it runs.
        pub fn entry(&self) -> Option<AppEntry> {
            match &self.dir {
                Some(dir) => find_in(dir, &self.app),
                None => find(&self.app),
            }
        }

        async fn connected(&self) -> Result<Client<Value>, LinkError> {
            let mut slot = self.client.lock().await;
            if let Some(client) = slot.as_ref().filter(|c| !c.is_closed()) {
                return Ok(client.clone());
            }
            let entry = self.entry().ok_or_else(|| LinkError::NotRunning {
                app: self.app.clone(),
            })?;
            let connected = match connect_entry(&entry, self.from.clone()).await {
                Err(MeshError::Client(ClientError::Rpc(e)))
                    if e.code == error_codes::APP_NOT_VERIFIED && self.unverified.is_some() =>
                {
                    let client = self.unverified.clone().unwrap_or_else(|| self.from.clone());
                    connect_entry(&entry, client).await
                }
                other => other,
            };
            let (client, _) = connected.map_err(|source| LinkError::Connect {
                app: self.app.clone(),
                source: Box::new(source),
            })?;
            *slot = Some(client.clone());
            Ok(client)
        }

        /// Forgets the connection: the next call connects again.
        pub async fn reset(&self) {
            *self.client.lock().await = None;
        }

        /// Calls `A` on the app. A call that never ran because the
        /// connection was gone (the app restarted, say) is retried once on
        /// a new connection; one that may have run is not.
        pub async fn call<A: RemoteAction>(&self, input: A::Input) -> Result<A::Output, LinkError> {
            let input = serde_json::to_value(input).map_err(|e| {
                LinkError::Action(ActionError::invalid_input(format!(
                    "cannot serialize the input of {}: {e}",
                    A::ID
                )))
            })?;
            let mut retried = false;
            loop {
                let client = self.connected().await?;
                match client.invoke(A::ID, input.clone()).await {
                    Ok(output) => {
                        return serde_json::from_value(output).map_err(|e| {
                            LinkError::Action(ActionError::internal(format!(
                                "unexpected output from {}'s {}: {e}",
                                self.app,
                                A::ID
                            )))
                        });
                    }
                    Err(e) => {
                        let e = e.into_action_error();
                        if is_connection_error(&e) {
                            self.reset().await;
                            if !retried && is_retryable(&e) {
                                retried = true;
                                continue;
                            }
                        }
                        return Err(LinkError::Action(e));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const APP: AppIdentity = AppIdentity::new("alpha", "Alpha", "ALPHA", "1.2.3");

    #[test]
    fn home_from_the_variable_else_the_state_dir() {
        assert_eq!(
            home_from(Some("/w".into()), Some("/s".into())),
            Some(PathBuf::from("/w"))
        );
        assert_eq!(
            home_from(Some(PathBuf::new()), Some("/s".into())),
            Some(PathBuf::from("/s/windlass"))
        );
        assert_eq!(home_from(None, None), None);
    }

    #[test]
    fn app_names() {
        assert!(valid_app_name("quarry"));
        assert!(valid_app_name("my-app2"));
        assert!(!valid_app_name(""));
        assert!(!valid_app_name("2x"));
        assert!(!valid_app_name("a.b"));
        assert!(!valid_app_name("A"));
        assert!(!valid_app_name("a:b"));
    }

    #[test]
    fn entries_round_trip_and_leave_optional_fields_out() {
        let entry = AppEntry::new(&APP, "/s/daemon.sock");
        let json = serde_json::to_value(&entry).unwrap();
        assert_eq!(json["format"], 1);
        assert_eq!(json["name"], "alpha");
        assert_eq!(json["display_name"], "Alpha");
        assert_eq!(json["version"], "1.2.3");
        assert_eq!(json["protocol_version"], PROTOCOL_VERSION);
        assert!(json.get("exe").is_none() && json.get("mcp").is_none());
        let back: AppEntry = serde_json::from_value(json).unwrap();
        assert_eq!(back, entry);
    }

    #[cfg(unix)]
    #[test]
    fn written_entries_are_found_while_live_and_removed_when_stale() {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("apps");
        let socket = dir.path().join("a.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();

        let registration = register_in(&apps, &AppEntry::new(&APP, &socket)).unwrap();
        assert_eq!(registration.path(), entry_path(&apps, "alpha"));
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&apps), 0o700);
        assert_eq!(mode(registration.path()), 0o600);
        let found = discover_in(&apps);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].socket, socket);
        assert!(find_in(&apps, "alpha").is_some());
        assert!(find_in(&apps, "beta").is_none());

        // A dead process: stale, ignored and removed.
        let mut dead = AppEntry::new(&APP, &socket);
        dead.name = "beta".into();
        dead.pid = u32::MAX - 1;
        std::mem::forget(register_in(&apps, &dead).unwrap());
        // An unreachable socket: stale too.
        let mut gone = AppEntry::new(&APP, dir.path().join("none.sock"));
        gone.name = "gamma".into();
        std::mem::forget(register_in(&apps, &gone).unwrap());
        // Not an entry, and an entry under the wrong file name: skipped.
        fs::write(apps.join("junk.json"), "{").unwrap();
        fs::write(
            apps.join("delta.json"),
            serde_json::to_vec(&AppEntry::new(&APP, &socket)).unwrap(),
        )
        .unwrap();
        let names: Vec<String> = discover_in(&apps).into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["alpha"]);
        assert!(!entry_path(&apps, "beta").exists());
        assert!(!entry_path(&apps, "gamma").exists());
        assert!(apps.join("junk.json").exists());

        // Dropping the registration removes the entry...
        drop(registration);
        assert!(!entry_path(&apps, "alpha").exists());
        assert!(discover_in(&apps).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_registration_leaves_another_daemons_entry_alone() {
        let dir = tempfile::tempdir().unwrap();
        let registration = register_in(dir.path(), &AppEntry::new(&APP, "/s")).unwrap();
        let mut other = AppEntry::new(&APP, "/s2");
        other.pid += 1;
        std::mem::forget(register_in(dir.path(), &other).unwrap());
        drop(registration);
        assert!(entry_path(dir.path(), "alpha").exists());
    }

    #[test]
    fn invalid_names_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut entry = AppEntry::new(&APP, "/s");
        entry.name = "../x".into();
        assert!(register_in(dir.path(), &entry).is_err());
    }
}
