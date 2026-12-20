//! Trusted connections: what a connection's stored secrets are bound to,
//! and the tags the user set that the workspace can't drop. Kept in a file
//! the user owns, outside every workspace (`<config dir>/quarry/
//! trusted-connections.json`, `$QUARRY_TRUSTED_CONNECTIONS_FILE`), on the
//! kernel's [`TrustedFingerprints`].
//!
//! ## Threat model
//!
//! An agent that can write the user's files (a coding agent whose harness
//! auto-approves edits, say) can edit `connections/<name>.toml` without
//! running anything. Two edits would matter:
//!
//! - **Repointing the server.** The password in the keychain is keyed by
//!   the workspace id and the connection's name, not by the server. Point
//!   `host` at a server the agent runs, call `connection.test` (a read,
//!   allowed), and the driver would hand it the password.
//! - **Dropping the `prod` tag.** Prod reads would then be allowed, and
//!   writes session-grantable.
//!
//! So each connection's [`fingerprint`] (engine, host, port, user,
//! database and Neon project) is recorded when the user confirms it, and a
//! password or Neon API key is sent only while the connection still has
//! that fingerprint ([`ConnectionTrust::check_secret`]). When it changes,
//! nobody's call sends it until the user runs `quarry connection trust
//! NAME` (`connection.trust`, the user's own clients only); agents get a
//! denial saying so. `prod`/`production` tags the user had are pinned in
//! the same record and added to whatever the file says
//! ([`ConnectionTrust::apply`]): a tag added in the file counts at once
//! (stricter), one removed from it still counts until the user confirms
//! the connection again.
//!
//! Migration: connections from builds before this record are recorded on
//! the first call from the user's own client that touches them (any
//! `quarry` command, the app), never on an agent's: an agent's call on an
//! unrecorded connection with a stored secret is denied, asking for the
//! user.
//!
//! What this doesn't cover: the record is per (workspace id, connection
//! name), so an agent can still add a connection of a new name pointing
//! anywhere, but no secret is stored for that name; and a process running
//! as the user can edit this file, the keychain prompt aside, like any
//! other file of theirs. Agents that can run arbitrary commands as the
//! user are outside what Quarry can contain (crate README, "Safety, in
//! layers").

use std::io;
use std::path::{Path, PathBuf};

use std::sync::Arc;

use windlass_core::action::{ActionError, Caller};
use windlass_core::trusted::{TrustCheck, TrustError, Trusted, TrustedFingerprints};

use crate::capstan::CapstanMesh;
use crate::workspace::{Connection, ConnectionFile, Engine, Workspace};

/// The tags that make every agent call ask (`builtin:prod`), and that the
/// record pins.
pub const PROD_TAGS: &[&str] = &["prod", "production"];

/// What `connection`'s secrets are bound to: [`fingerprint`] of its file,
/// or, through a Capstan forward (`via`), the cluster service in place of
/// the host and port: `postgres app@capstan://kind-dev/shop/service/
/// postgres:5432/app`. A forward's local port changes every time; the
/// service doesn't, and repointing `via` at another cluster changes it.
pub fn connection_fingerprint(connection: &Connection) -> String {
    let file = &connection.file;
    match &connection.via {
        Some(via) => {
            let text = |s: &Option<String>| s.clone().unwrap_or_default();
            let mut out = format!(
                "{} {}@{}/{}",
                file.engine.as_str(),
                text(&file.user),
                via.identity(),
                text(&file.database),
            );
            if let Some(neon) = &file.neon {
                out.push_str(&format!(" neon:{}", neon.project_id));
            }
            out
        }
        None => fingerprint(file),
    }
}

/// What a connection's secrets are bound to: `postgres app@db.internal:
/// 5432/app`, plus ` neon:<project>` for a `[neon]` block; for file
/// engines, `sqlite <path>`. The host is compared without case, and a port
/// left out is the engine's default.
pub fn fingerprint(file: &ConnectionFile) -> String {
    let text = |s: &Option<String>| s.clone().unwrap_or_default();
    match file.engine {
        Engine::Sqlite | Engine::Duckdb => {
            format!("{} {}", file.engine.as_str(), text(&file.path))
        }
        Engine::Postgres | Engine::Mysql => {
            let port = file.port.unwrap_or(match file.engine {
                Engine::Mysql => 3306,
                _ => 5432,
            });
            let mut out = format!(
                "{} {}@{}:{port}/{}",
                file.engine.as_str(),
                text(&file.user),
                text(&file.host).to_ascii_lowercase(),
                text(&file.database),
            );
            if let Some(neon) = &file.neon {
                out.push_str(&format!(" neon:{}", neon.project_id));
            }
            out
        }
    }
}

/// The `prod` tags of `file`.
fn prod_tags(file: &ConnectionFile) -> Vec<String> {
    file.tags
        .iter()
        .filter(|t| PROD_TAGS.iter().any(|p| t.eq_ignore_ascii_case(p)))
        .cloned()
        .collect()
}

/// The command that confirms `name`.
pub fn trust_command(name: &str) -> String {
    format!("quarry connection trust {name}")
}

/// The user's trusted connections (see the module docs). A registry
/// service.
#[derive(Debug, Default)]
pub struct ConnectionTrust {
    store: TrustedFingerprints,
    /// Capstan, for connections with `via`: their forwards and their
    /// contexts' prod tags ([`crate::capstan`]).
    capstan: Option<Arc<CapstanMesh>>,
}

impl ConnectionTrust {
    /// The record in `path`, re-read on every call.
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self {
            store: TrustedFingerprints::file(path),
            capstan: None,
        }
    }

    /// A record in memory only (tests, and nowhere to store one).
    pub fn memory() -> Self {
        Self::default()
    }

    /// Connections with `via` reach their servers through `capstan`, and
    /// are prod when Capstan says their context is.
    #[must_use]
    pub fn with_capstan(mut self, capstan: Arc<CapstanMesh>) -> Self {
        self.capstan = Some(capstan);
        self
    }

    /// Capstan, if this process can reach it ([`with_capstan`](Self::with_capstan)).
    pub fn capstan(&self) -> Option<&Arc<CapstanMesh>> {
        self.capstan.as_ref()
    }

    pub fn path(&self) -> Option<&Path> {
        self.store.path()
    }

    /// The kernel's record.
    pub fn store(&self) -> &TrustedFingerprints {
        &self.store
    }

    /// What the user confirmed for `name` in `workspace`, if anything.
    pub fn get(&self, workspace: &Workspace, name: &str) -> Option<Trusted> {
        self.store.get(&workspace.manifest().id, name)
    }

    /// `connection` as the policy sees it: its file's tags plus the ones
    /// the user pinned, plus `prod` when it goes through Capstan (`via`)
    /// and Capstan counts its context as prod, or can't say
    /// ([`CapstanMesh::cached`]).
    pub fn apply(&self, workspace: &Workspace, mut connection: Connection) -> Connection {
        if let Some(trusted) = self.get(workspace, &connection.name) {
            for tag in trusted.pinned {
                if !connection.has_tag(&tag) {
                    connection.file.tags.push(tag);
                }
            }
        }
        if let Some(via) = &connection.via {
            let prod = self
                .capstan
                .as_ref()
                .and_then(|c| c.cached(via.context.trim()))
                .unwrap_or(true);
            if prod && !connection.is_prod() {
                connection.file.tags.push(PROD_TAGS[0].to_owned());
            }
        }
        connection
    }

    /// A call from the user's own client touches `connection` (as its file
    /// says): the first time, it is recorded as it is (migration from
    /// builds without the record); `prod` tags the file has gained are
    /// pinned. Best effort: a record that can't be written changes nothing
    /// for the call. Nothing for agents.
    pub fn note(&self, caller: &Caller, workspace: &Workspace, connection: &Connection) {
        if caller.is_agent() {
            return;
        }
        let tags = prod_tags(&connection.file);
        let now = connection_fingerprint(connection);
        let _ = self
            .store
            .update(&workspace.manifest().id, &connection.name, |entry| {
                let mut entry = entry.unwrap_or_else(|| Trusted {
                    scope: String::new(),
                    name: String::new(),
                    fingerprint: now,
                    pinned: Vec::new(),
                });
                for tag in tags {
                    if !entry.pinned.iter().any(|p| p.eq_ignore_ascii_case(&tag)) {
                        entry.pinned.push(tag);
                    }
                }
                Some(entry)
            });
    }

    /// `connection.trust`: the user confirms `connection` as its file says
    /// now: its fingerprint, and its `prod` tags as the pinned ones (a tag
    /// removed from the file stops counting here). Returns the fingerprint
    /// it replaces, if another, and the new record.
    pub fn trust(
        &self,
        caller: &Caller,
        workspace: &Workspace,
        connection: &Connection,
    ) -> Result<(Option<String>, Trusted), TrustError> {
        let before = self.get(workspace, &connection.name).map(|t| t.fingerprint);
        let entry = Trusted {
            scope: workspace.manifest().id.clone(),
            name: connection.name.clone(),
            fingerprint: connection_fingerprint(connection),
            pinned: prod_tags(&connection.file),
        };
        let trusted = self.store.trust(caller, entry)?;
        let replaced = before.filter(|b| *b != trusted.fingerprint);
        Ok((replaced, trusted))
    }

    /// `connection.use_branch` moved `name` to another Neon branch (a host
    /// the Neon API gave for the connection's own project): if the user
    /// trusted it as it was (`before`), it stays trusted as it is now
    /// (`after`). An untrusted connection stays untrusted.
    pub fn moved(
        &self,
        workspace: &Workspace,
        name: &str,
        before: &ConnectionFile,
        after: &ConnectionFile,
    ) -> io::Result<()> {
        let id = &workspace.manifest().id;
        if self.store.check(id, name, &fingerprint(before)) != TrustCheck::Trusted {
            return Ok(());
        }
        let now = fingerprint(after);
        self.store.update(id, name, |entry| {
            entry.map(|mut e| {
                e.fingerprint = now;
                e
            })
        })?;
        Ok(())
    }

    /// Before a stored secret (password, Neon API key) of `connection` is
    /// sent: `Ok` if the user confirmed the connection as it is. The user's
    /// own first call on an unrecorded connection records it; any other
    /// case is a denial saying how the user confirms it.
    pub fn check_secret(
        &self,
        caller: &Caller,
        workspace: &Workspace,
        connection: &Connection,
    ) -> Result<(), ActionError> {
        let id = &workspace.manifest().id;
        let name = &connection.name;
        let now = connection_fingerprint(connection);
        match self.store.check(id, name, &now) {
            TrustCheck::Trusted => Ok(()),
            TrustCheck::Unrecorded if caller.acts_for_user() => {
                self.note(caller, workspace, connection);
                match self.store.check(id, name, &now) {
                    TrustCheck::Trusted => Ok(()),
                    _ => Err(ActionError::failed(format!(
                        "cannot record connection {name:?} as trusted (is the trusted \
                         connections file writable?)"
                    ))),
                }
            }
            TrustCheck::Unrecorded => Err(ActionError::denied(format!(
                "the user hasn't confirmed connection {name:?} ({now}) since Quarry started \
                 binding passwords to the server they were stored for, so its password is not \
                 sent. Ask the user to run `{}` (or any quarry command on it) in their own \
                 terminal.",
                trust_command(name)
            ))),
            TrustCheck::Changed { trusted } if caller.acts_for_user() => {
                Err(ActionError::denied(format!(
                    "connection {name:?} now points at {now}, not {trusted}, the server its \
                     password was stored for, so the password is not sent. If you made this \
                     change, run `{}`.",
                    trust_command(name)
                )))
            }
            TrustCheck::Changed { trusted } => Err(ActionError::denied(format!(
                "connection {name:?} now points at {now}, not {trusted}, the server the user \
                 stored its password for, so the password is not sent. Ask the user to check \
                 connections/{name}.toml and run `{}` in their own terminal if the change is \
                 theirs.",
                trust_command(name)
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::workspace::NeonConfig;

    fn pg(host: &str, tags: &[&str]) -> Connection {
        Connection {
            via: None,
            name: "app".into(),
            file: ConnectionFile {
                engine: Engine::Postgres,
                host: Some(host.into()),
                port: None,
                database: Some("app".into()),
                user: Some("app".into()),
                path: None,
                sslmode: None,
                tags: tags.iter().map(|t| (*t).to_owned()).collect(),
                neon: None,
            },
        }
    }

    fn user() -> Caller {
        Caller::Cli { client: "c".into() }
    }

    fn agent() -> Caller {
        Caller::Mcp { client: "m".into() }
    }

    #[test]
    fn fingerprints() {
        let mut c = pg("DB.internal", &[]);
        assert_eq!(fingerprint(&c.file), "postgres app@db.internal:5432/app");
        c.file.port = Some(5432);
        assert_eq!(fingerprint(&c.file), "postgres app@db.internal:5432/app");
        c.file.neon = Some(NeonConfig {
            project_id: "p-1".into(),
            branch: Some("br-1".into()),
        });
        assert_eq!(
            fingerprint(&c.file),
            "postgres app@db.internal:5432/app neon:p-1",
            "the branch is not part of it: the host is"
        );
        c.file.engine = Engine::Mysql;
        c.file.port = None;
        c.file.neon = None;
        assert_eq!(fingerprint(&c.file), "mysql app@db.internal:3306/app");
        // Tags and sslmode don't count.
        let mut tagged = pg("db.internal", &["prod"]);
        tagged.file.sslmode = Some("require".into());
        assert_eq!(
            fingerprint(&tagged.file),
            fingerprint(&pg("db.internal", &[]).file)
        );
    }

    #[test]
    fn secrets_follow_the_confirmed_server() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = Workspace::init(tmp.path(), None).unwrap();
        let trust = ConnectionTrust::memory();
        let real = pg("db.internal", &["prod"]);
        // Never recorded: agents are refused, the user's call records it.
        let e = trust.check_secret(&agent(), &workspace, &real).unwrap_err();
        assert!(e.message.contains("quarry connection trust app"), "{e:?}");
        trust.check_secret(&user(), &workspace, &real).unwrap();
        trust.check_secret(&agent(), &workspace, &real).unwrap();
        // Repointed: nobody sends it until the user confirms.
        let evil = pg("evil.example", &[]);
        let e = trust.check_secret(&agent(), &workspace, &evil).unwrap_err();
        assert!(e.message.contains("evil.example"), "{e:?}");
        assert!(trust.check_secret(&user(), &workspace, &evil).is_err());
        assert!(matches!(
            trust.trust(&agent(), &workspace, &evil),
            Err(TrustError::NotTheUser)
        ));
        let (replaced, now) = trust.trust(&user(), &workspace, &evil).unwrap();
        assert_eq!(
            replaced.as_deref(),
            Some("postgres app@db.internal:5432/app")
        );
        assert!(now.pinned.is_empty(), "confirming drops a removed tag");
        trust.check_secret(&agent(), &workspace, &evil).unwrap();
    }

    fn via(context: &str) -> Connection {
        Connection {
            via: Some(crate::workspace::ServiceRef {
                capstan: "svc/postgres".into(),
                context: context.into(),
                namespace: "shop".into(),
                port: 5432,
            }),
            ..pg("ignored", &[])
        }
    }

    #[test]
    fn a_connection_through_capstan_is_bound_to_the_service() {
        assert_eq!(
            connection_fingerprint(&via("kind-dev")),
            "postgres app@capstan://kind-dev/shop/service/postgres:5432/app"
        );
        assert_ne!(
            connection_fingerprint(&via("kind-dev")),
            connection_fingerprint(&via("eks-prod"))
        );
        // Without `via`, the file's fingerprint.
        let plain = pg("db.internal", &[]);
        assert_eq!(connection_fingerprint(&plain), fingerprint(&plain.file));
        // A password stored for the kind service isn't sent once `via`
        // points at another cluster.
        let tmp = tempfile::tempdir().unwrap();
        let workspace = Workspace::init(tmp.path(), None).unwrap();
        let trust = ConnectionTrust::memory();
        trust
            .check_secret(&user(), &workspace, &via("kind-dev"))
            .unwrap();
        trust
            .check_secret(&agent(), &workspace, &via("kind-dev"))
            .unwrap();
        assert!(
            trust
                .check_secret(&agent(), &workspace, &via("eks-prod"))
                .is_err()
        );
    }

    #[test]
    fn a_connection_through_capstan_is_prod_unless_capstan_says_otherwise() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = Workspace::init(tmp.path(), None).unwrap();
        // Nobody to ask: prod.
        let trust = ConnectionTrust::memory();
        assert!(trust.apply(&workspace, via("kind-dev")).is_prod());
        // Capstan hasn't said (yet): prod.
        let mesh = Arc::new(CapstanMesh::new(windlass_protocol::mesh::Link::new(
            "capstan",
            &windlass_protocol::AppIdentity::new("quarry", "Quarry", "QUARRY", "0"),
        )));
        let trust = ConnectionTrust::memory().with_capstan(Arc::clone(&mesh));
        assert!(trust.apply(&workspace, via("kind-dev")).is_prod());
        // A connection without `via` keeps its own tags.
        assert!(!trust.apply(&workspace, pg("db", &[])).is_prod());
    }

    #[test]
    fn prod_tags_are_pinned() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = Workspace::init(tmp.path(), None).unwrap();
        let trust = ConnectionTrust::memory();
        trust.note(&user(), &workspace, &pg("db", &["prod", "eu"]));
        // An agent's call records nothing.
        let other = Connection {
            name: "other".into(),
            ..pg("db", &["prod"])
        };
        trust.note(&agent(), &workspace, &other);
        assert!(trust.get(&workspace, "other").is_none());
        // The tag dropped from the file still counts; added ones count too.
        let edited = trust.apply(&workspace, pg("db", &["Production"]));
        assert!(edited.is_prod());
        assert_eq!(edited.file.tags, ["Production", "prod"]);
        // The user's call pins the added one.
        trust.note(&user(), &workspace, &pg("db", &["Production"]));
        assert_eq!(
            trust.get(&workspace, "app").unwrap().pinned,
            ["prod", "Production"]
        );
        // Confirming the file as it is drops what it no longer says.
        trust.trust(&user(), &workspace, &pg("db", &[])).unwrap();
        assert!(!trust.apply(&workspace, pg("db", &[])).is_prod());
    }
}
