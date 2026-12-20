//! [`TrustedFingerprints`]: what the user confirmed about objects defined
//! inside their roots, kept in a file the user owns, outside every root.
//!
//! A root's files are as easy for an agent to edit as for the user. When a
//! secret belongs to an object a root file defines (a database password to
//! the connection file that names its server), an edit to the file would
//! send the secret wherever the file now points. So a product records the
//! object's *fingerprint* (the server's identity, say) when the user
//! confirms it, and uses the secret only while the object still has that
//! fingerprint ([`TrustedFingerprints::check`]). Only the user's own
//! clients confirm ([`TrustedFingerprints::trust`]).
//!
//! An entry also holds *pinned* labels: ones the user set that make the
//! product's policy stricter (a `prod` tag). The product adds them to what
//! the files say, so an edit to a root file can't remove them; only the
//! user's own client can ([`TrustedFingerprints::trust`] with fewer pins).
//!
//! Entries are keyed by a scope (a root's id, say) and a name (the object
//! within it). The file is JSON, `{"trusted": [{"scope", "name",
//! "fingerprint", "pinned"}]}`, sorted by scope and name. [`file`] re-reads
//! it on every call, so a daemon sees what the user's CLI recorded; every
//! write holds an OS lock on `<file>.lock` and keeps what other processes
//! wrote since. An unreadable or invalid file counts as empty: nothing is
//! trusted, so secrets aren't used rather than sent anywhere.
//!
//! [`file`]: TrustedFingerprints::file

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::action::Caller;
use crate::user_file;

/// One confirmed object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trusted {
    /// What the object belongs to (a root's id).
    pub scope: String,
    /// The object within it (a connection's name).
    pub name: String,
    /// What the user confirmed: the product's fingerprint of the object.
    pub fingerprint: String,
    /// Labels the user set that a root file can't remove.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TrustedFile {
    #[serde(default)]
    trusted: Vec<Trusted>,
}

/// What [`TrustedFingerprints::check`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustCheck {
    /// The object has the fingerprint the user confirmed.
    Trusted,
    /// Nothing was ever recorded for it.
    Unrecorded,
    /// The user confirmed another fingerprint: the object changed since.
    Changed { trusted: String },
}

/// Why [`TrustedFingerprints::trust`] refused.
#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    /// Only the user's own clients may confirm.
    #[error("only the user can confirm what a secret is sent to")]
    NotTheUser,
    #[error("cannot update the list of trusted objects: {0}")]
    Io(#[from] io::Error),
}

type Key = (String, String);
type Entries = BTreeMap<Key, Trusted>;

/// The user's confirmed fingerprints (see the module docs). A registry
/// service, usually inside a product's own type.
pub struct TrustedFingerprints {
    path: Option<PathBuf>,
    /// The whole list, when there is no file.
    memory: Mutex<Entries>,
}

impl fmt::Debug for TrustedFingerprints {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrustedFingerprints")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Default for TrustedFingerprints {
    fn default() -> Self {
        Self::memory()
    }
}

fn read_file(path: &Path) -> Entries {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<TrustedFile>(&t).ok())
        .map(|f| {
            f.trusted
                .into_iter()
                .map(|e| ((e.scope.clone(), e.name.clone()), e))
                .collect()
        })
        .unwrap_or_default()
}

fn write_file(path: &Path, entries: &Entries) -> io::Result<()> {
    let file = TrustedFile {
        trusted: entries.values().cloned().collect(),
    };
    let text = serde_json::to_string_pretty(&file).map_err(io::Error::other)?;
    user_file::write_atomic(path, &text)
}

fn key(scope: &str, name: &str) -> Key {
    (scope.to_owned(), name.to_owned())
}

impl TrustedFingerprints {
    /// A list in memory only (tests, or nowhere to store one).
    pub fn memory() -> Self {
        Self {
            path: None,
            memory: Mutex::default(),
        }
    }

    /// The list in `path`, re-read on every call, so several processes
    /// (the daemon, the CLI) share it.
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self {
            path: Some(path.into()),
            memory: Mutex::default(),
        }
    }

    /// The file, if the list has one.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn lock(&self) -> MutexGuard<'_, Entries> {
        // Each critical section is one map operation.
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn snapshot(&self) -> Entries {
        match &self.path {
            Some(path) => read_file(path),
            None => self.lock().clone(),
        }
    }

    /// Every entry, sorted by scope and name.
    pub fn list(&self) -> Vec<Trusted> {
        self.snapshot().into_values().collect()
    }

    /// The entry for `name` in `scope`, if any.
    pub fn get(&self, scope: &str, name: &str) -> Option<Trusted> {
        self.snapshot().remove(&key(scope, name))
    }

    /// Whether `name` in `scope` still has the fingerprint the user
    /// confirmed.
    pub fn check(&self, scope: &str, name: &str, fingerprint: &str) -> TrustCheck {
        match self.get(scope, name) {
            Some(t) if t.fingerprint == fingerprint => TrustCheck::Trusted,
            Some(t) => TrustCheck::Changed {
                trusted: t.fingerprint,
            },
            None => TrustCheck::Unrecorded,
        }
    }

    /// Changes the entry for `name` in `scope` in one read-modify-write
    /// (under the file lock): `change` gets the current entry and returns
    /// the new one (`None`: remove it). Returns the new entry. Unchecked:
    /// the caller made sure the user asked, or that the change only adds
    /// strictness ([`trust`](Self::trust) checks).
    pub fn update(
        &self,
        scope: &str,
        name: &str,
        change: impl FnOnce(Option<Trusted>) -> Option<Trusted>,
    ) -> io::Result<Option<Trusted>> {
        let k = key(scope, name);
        let apply = |entries: &mut Entries| {
            let old = entries.remove(&k);
            let changed = change(old.clone());
            let new = changed.map(|mut e| {
                e.scope = scope.to_owned();
                e.name = name.to_owned();
                e
            });
            if let Some(e) = &new {
                entries.insert(k.clone(), e.clone());
            }
            (old != new, new)
        };
        match &self.path {
            Some(path) => {
                // Released when dropped, after the rename.
                let _lock = user_file::lock(path)?;
                let mut entries = read_file(path);
                let (changed, new) = apply(&mut entries);
                if changed {
                    write_file(path, &entries)?;
                }
                Ok(new)
            }
            None => Ok(apply(&mut self.lock()).1),
        }
    }

    /// Records `entry`, replacing any entry for the same object.
    /// Unchecked: the caller made sure the user asked.
    pub fn record(&self, entry: Trusted) -> io::Result<()> {
        let (scope, name) = (entry.scope.clone(), entry.name.clone());
        self.update(&scope, &name, |_| Some(entry))?;
        Ok(())
    }

    /// Confirms `entry` (replacing any entry for the same object, pins
    /// included), if `caller` is one of the user's own clients.
    pub fn trust(&self, caller: &Caller, entry: Trusted) -> Result<Trusted, TrustError> {
        if caller.is_agent() {
            return Err(TrustError::NotTheUser);
        }
        self.record(entry.clone())?;
        Ok(entry)
    }

    /// Adds `labels` to the pins of an entry that exists (case-insensitive,
    /// keeping the ones it has). Adding a pin only makes a policy stricter,
    /// so it needs no check. Returns whether anything changed.
    pub fn pin(&self, scope: &str, name: &str, labels: &[String]) -> io::Result<bool> {
        let mut added = false;
        self.update(scope, name, |entry| {
            let mut entry = entry?;
            for label in labels {
                if !entry.pinned.iter().any(|p| p.eq_ignore_ascii_case(label)) {
                    entry.pinned.push(label.clone());
                    added = true;
                }
            }
            Some(entry)
        })?;
        Ok(added)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn user() -> Caller {
        Caller::Cli { client: "c".into() }
    }

    fn agent() -> Caller {
        Caller::Mcp { client: "m".into() }
    }

    fn entry(fingerprint: &str, pinned: &[&str]) -> Trusted {
        Trusted {
            scope: "ws-1".into(),
            name: "app".into(),
            fingerprint: fingerprint.into(),
            pinned: pinned.iter().map(|p| (*p).to_owned()).collect(),
        }
    }

    #[test]
    fn only_the_user_confirms_and_a_change_is_seen() {
        let trusted = TrustedFingerprints::memory();
        assert_eq!(trusted.check("ws-1", "app", "a"), TrustCheck::Unrecorded);
        assert!(matches!(
            trusted.trust(&agent(), entry("a", &[])),
            Err(TrustError::NotTheUser)
        ));
        assert_eq!(trusted.check("ws-1", "app", "a"), TrustCheck::Unrecorded);
        trusted.trust(&user(), entry("a", &["prod"])).unwrap();
        assert_eq!(trusted.check("ws-1", "app", "a"), TrustCheck::Trusted);
        assert_eq!(
            trusted.check("ws-1", "app", "b"),
            TrustCheck::Changed {
                trusted: "a".into()
            }
        );
        assert_eq!(trusted.check("ws-2", "app", "a"), TrustCheck::Unrecorded);
    }

    #[test]
    fn pins_only_grow_without_the_user() {
        let trusted = TrustedFingerprints::memory();
        // Nothing to pin to yet.
        assert!(!trusted.pin("ws-1", "app", &["prod".into()]).unwrap());
        assert!(trusted.get("ws-1", "app").is_none());
        trusted.trust(&user(), entry("a", &["prod"])).unwrap();
        assert!(!trusted.pin("ws-1", "app", &["PROD".into()]).unwrap());
        assert!(trusted.pin("ws-1", "app", &["production".into()]).unwrap());
        assert_eq!(
            trusted.get("ws-1", "app").unwrap().pinned,
            ["prod", "production"]
        );
        // The user's own confirmation replaces them.
        trusted.trust(&user(), entry("a", &[])).unwrap();
        assert!(trusted.get("ws-1", "app").unwrap().pinned.is_empty());
    }

    #[test]
    fn a_shared_file_is_reread_and_concurrent_writers_all_land() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("missing/dir/trusted.json");
        let daemon = TrustedFingerprints::file(&path);
        let cli = TrustedFingerprints::file(&path);
        cli.trust(&user(), entry("a", &["prod"])).unwrap();
        assert_eq!(daemon.check("ws-1", "app", "a"), TrustCheck::Trusted);
        std::thread::scope(|scope| {
            for i in 0..16 {
                let path = path.clone();
                scope.spawn(move || {
                    TrustedFingerprints::file(path)
                        .record(Trusted {
                            scope: "ws-2".into(),
                            name: format!("c{i}"),
                            fingerprint: "x".into(),
                            pinned: vec![],
                        })
                        .unwrap();
                });
            }
        });
        assert_eq!(daemon.list().len(), 17);
        assert_eq!(
            std::fs::read_to_string(&path)
                .unwrap()
                .lines()
                .take(7)
                .collect::<Vec<_>>()
                .join("\n"),
            "{\n  \"trusted\": [\n    {\n      \"scope\": \"ws-1\",\n      \"name\": \"app\",\n      \
             \"fingerprint\": \"a\",\n      \"pinned\": ["
        );
        // A broken file trusts nothing.
        std::fs::write(&path, "{").unwrap();
        assert_eq!(daemon.check("ws-1", "app", "a"), TrustCheck::Unrecorded);
        assert!(daemon.list().is_empty());
    }
}
