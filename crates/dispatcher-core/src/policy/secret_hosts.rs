//! [`SecretHosts`]: where each workspace secret may be sent
//! (ARCHITECTURE.md §5, "Secrets", and §9).
//!
//! A workspace's files are as easy for an agent to edit as for the user. An
//! agent that changes `environments/dev.toml`'s `base_url` to a host it
//! controls would, on its next send, have Dispatcher interpolate the user's
//! token into a request to that host: sends to loopback and in `dev` are
//! allowed without asking. So Dispatcher binds each secret to the
//! destinations (scheme, host and port: the URL's origin) the user sent it
//! to, and asks every time an agent's or MCP client's send would take a
//! secret anywhere else (`request.send`).
//!
//! - The user's own sends record their destinations: the first send of a
//!   secret migrates it. They never ask.
//! - Only the user records: their own sends, and `secret.add_host`
//!   (`dispatch secret hosts NAME --env ENV --add ORIGIN`). Approving an
//!   agent's send records nothing: "allow for session" there is an
//!   in-memory session grant, gone when the daemon restarts.
//! - The record is the kernel's [`TrustedFingerprints`], a JSON file the
//!   user owns next to the known workspaces, outside every workspace:
//!   scope = workspace id, name = `<environment>/<secret>@<origin>`,
//!   fingerprint = the origin. Re-read on every call, so a daemon sees what
//!   the user's CLI recorded; an unreadable file binds nothing (agents are
//!   asked).

use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use windlass_core::trusted::{TrustCheck, TrustError, Trusted, TrustedFingerprints};

use crate::action::Caller;

/// One recorded destination of a secret.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct SecretHost {
    /// The workspace id the secret belongs to.
    pub workspace_id: String,
    /// The environment key.
    pub environment: String,
    /// The secret's name.
    pub name: String,
    /// Where it may be sent: scheme, host and port (the default port is
    /// left out), e.g. `https://api.example.com`.
    pub origin: String,
}

impl SecretHost {
    fn entry_name(&self) -> String {
        entry_name(&self.environment, &self.name, &self.origin)
    }

    fn from_trusted(t: &Trusted) -> Option<Self> {
        let key = t.name.strip_suffix(&format!("@{}", t.fingerprint))?;
        // Environment keys are file stems: no `/`.
        let (environment, name) = key.split_once('/')?;
        Some(Self {
            workspace_id: t.scope.clone(),
            environment: environment.to_owned(),
            name: name.to_owned(),
            origin: t.fingerprint.clone(),
        })
    }
}

fn entry_name(environment: &str, name: &str, origin: &str) -> String {
    format!("{environment}/{name}@{origin}")
}

/// The origin of `url` as bindings store it (`scheme://host[:port]`, the
/// default port left out), or `None` for a URL without one.
pub fn origin_of(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    let origin = url.origin();
    origin.is_tuple().then(|| origin.ascii_serialization())
}

/// Where each workspace secret may be sent (see the module docs). A
/// registry service.
#[derive(Debug, Default)]
pub struct SecretHosts {
    trusted: TrustedFingerprints,
}

impl SecretHosts {
    /// In memory only (tests, embedded hosts without a state directory).
    pub fn memory() -> Self {
        Self::default()
    }

    /// The bindings in `path`, re-read on every call.
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self {
            trusted: TrustedFingerprints::file(path),
        }
    }

    /// The file, if the bindings have one.
    pub fn path(&self) -> Option<&Path> {
        self.trusted.path()
    }

    /// Whether the secret `name` of `workspace_id`'s environment
    /// `environment` may go to `origin`.
    pub fn is_bound(
        &self,
        workspace_id: &str,
        environment: &str,
        name: &str,
        origin: &str,
    ) -> bool {
        self.trusted
            .check(workspace_id, &entry_name(environment, name, origin), origin)
            == TrustCheck::Trusted
    }

    /// The origins the secret may go to, sorted.
    pub fn origins(&self, workspace_id: &str, environment: &str, name: &str) -> Vec<String> {
        self.list()
            .into_iter()
            .filter(|h| {
                h.workspace_id == workspace_id && h.environment == environment && h.name == name
            })
            .map(|h| h.origin)
            .collect()
    }

    /// Every binding, sorted by workspace, environment, name and origin.
    pub fn list(&self) -> Vec<SecretHost> {
        let mut list: Vec<SecretHost> = self
            .trusted
            .list()
            .iter()
            .filter_map(SecretHost::from_trusted)
            .collect();
        list.sort();
        list
    }

    /// Records that `host`'s secret may go to its origin, if `caller` is
    /// one of the user's own clients (an agent never adds a host). Returns
    /// whether it is new.
    pub fn bind(&self, caller: &Caller, host: &SecretHost) -> Result<bool, TrustError> {
        if self.is_bound(
            &host.workspace_id,
            &host.environment,
            &host.name,
            &host.origin,
        ) {
            return Ok(false);
        }
        self.trusted.trust(
            caller,
            Trusted {
                scope: host.workspace_id.clone(),
                name: host.entry_name(),
                fingerprint: host.origin.clone(),
                pinned: Vec::new(),
            },
        )?;
        Ok(true)
    }

    /// Removes the bindings `remove` returns `true` for, if `caller` is one
    /// of the user's own clients. Returns the removed ones.
    pub fn revoke(
        &self,
        caller: &Caller,
        remove: impl Fn(&SecretHost) -> bool,
    ) -> Result<Vec<SecretHost>, TrustError> {
        if caller.is_agent() {
            return Err(TrustError::NotTheUser);
        }
        let mut removed = Vec::new();
        for host in self.list().into_iter().filter(|h| remove(h)) {
            self.trusted
                .update(&host.workspace_id, &host.entry_name(), |_| None)?;
            removed.push(host);
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user() -> Caller {
        Caller::Cli {
            client: "dispatch".into(),
        }
    }

    fn agent() -> Caller {
        Caller::Mcp {
            client: "claude-code".into(),
        }
    }

    fn host(env: &str, name: &str, origin: &str) -> SecretHost {
        SecretHost {
            workspace_id: "ws-1".into(),
            environment: env.into(),
            name: name.into(),
            origin: origin.into(),
        }
    }

    #[test]
    fn origins() {
        assert_eq!(
            origin_of("https://API.example.com:443/x?y").as_deref(),
            Some("https://api.example.com")
        );
        assert_eq!(
            origin_of("http://127.0.0.1:8080/").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            origin_of("http://[::1]:3000").as_deref(),
            Some("http://[::1]:3000")
        );
        assert_eq!(origin_of("data:text/plain,x"), None);
        assert_eq!(origin_of("not a url"), None);
    }

    #[test]
    fn only_the_user_binds_and_revokes() {
        let hosts = SecretHosts::memory();
        let h = host("dev", "token", "https://api.example.com");
        assert!(!hosts.is_bound("ws-1", "dev", "token", "https://api.example.com"));
        assert!(matches!(
            hosts.bind(&agent(), &h),
            Err(TrustError::NotTheUser)
        ));
        assert!(hosts.list().is_empty());
        assert!(hosts.bind(&user(), &h).unwrap());
        assert!(!hosts.bind(&user(), &h).unwrap());
        assert!(hosts.is_bound("ws-1", "dev", "token", "https://api.example.com"));
        // Another port, scheme, environment or workspace is another binding.
        assert!(!hosts.is_bound("ws-1", "dev", "token", "https://api.example.com:8443"));
        assert!(!hosts.is_bound("ws-1", "dev", "token", "http://api.example.com"));
        assert!(!hosts.is_bound("ws-1", "prod", "token", "https://api.example.com"));
        assert!(!hosts.is_bound("ws-2", "dev", "token", "https://api.example.com"));
        hosts
            .bind(&user(), &host("dev", "token", "http://127.0.0.1:9"))
            .unwrap();
        assert_eq!(
            hosts.origins("ws-1", "dev", "token"),
            ["http://127.0.0.1:9", "https://api.example.com"]
        );
        assert!(matches!(
            hosts.revoke(&agent(), |_| true),
            Err(TrustError::NotTheUser)
        ));
        let removed = hosts
            .revoke(&user(), |h| h.origin == "http://127.0.0.1:9")
            .unwrap();
        assert_eq!(removed, [host("dev", "token", "http://127.0.0.1:9")]);
        assert_eq!(hosts.list(), [h]);
    }

    #[test]
    fn a_shared_file_is_reread() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state/secret-hosts.json");
        let daemon = SecretHosts::file(&path);
        let cli = SecretHosts::file(&path);
        cli.bind(&user(), &host("dev", "api.key-1", "https://a.example"))
            .unwrap();
        assert!(daemon.is_bound("ws-1", "dev", "api.key-1", "https://a.example"));
        assert_eq!(
            daemon.list(),
            [host("dev", "api.key-1", "https://a.example")]
        );
        // A broken file binds nothing.
        std::fs::write(&path, "{").unwrap();
        assert!(!daemon.is_bound("ws-1", "dev", "api.key-1", "https://a.example"));
    }
}
