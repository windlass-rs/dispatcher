//! `capstan.toml`: the user's own Capstan settings, next to (never inside)
//! the kubeconfig. It holds what the kubeconfig can't say: which contexts
//! are prod, and which namespaces agents may never change.
//!
//! ```toml
//! # Contexts with no entry, or whose entry no longer matches: prod when
//! # their name or server says so ("prod" anywhere), or always with this on.
//! unknown_is_prod = false
//! # On every context, on top of kube-system, kube-public, kube-node-lease.
//! protected_namespaces = ["cert-manager"]
//!
//! [contexts.kind-dev]
//! server = "https://127.0.0.1:6443"   # the fingerprint: where the context
//! user = "kind-dev"                   # pointed when it was tagged
//! tags = ["dev"]
//! protected_namespaces = ["payments"]
//! ```
//!
//! Only the user writes it (`context.tag` is user-only; agents are denied
//! by a fixed rule). An entry applies only while its context still points
//! at the same server and user ([`Fingerprint`]): a repointed context loses
//! its tags, except that a stale `prod` tag still counts (stale tags only
//! ever tighten), and the prod heuristics apply again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Namespaces agents may never change, on every context.
pub const DEFAULT_PROTECTED: &[&str] = &["kube-system", "kube-public", "kube-node-lease"];

/// Tags that make a context prod (case-insensitive).
pub const PROD_TAGS: &[&str] = &["prod", "production"];

/// The file, as written.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    /// Treat every context without a (matching) entry as prod, whatever
    /// its name. For cautious users; default `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unknown_is_prod: bool,
    /// Namespaces agents may never change on any context, on top of
    /// `kube-system`, `kube-public` and `kube-node-lease`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_namespaces: Vec<String>,
    /// Per-context settings, by kubeconfig context name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub contexts: BTreeMap<String, ContextEntry>,
}

/// One context's settings, bound to where it pointed when they were set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextEntry {
    /// The cluster's server URL when the entry was written.
    pub server: String,
    /// The kubeconfig user when the entry was written.
    pub user: String,
    /// `prod` (or `production`) makes the context prod; other tags are
    /// labels (`staging`, `dev`). An empty list on a context whose name says
    /// prod is the user's "this is not prod".
    #[serde(default)]
    pub tags: Vec<String>,
    /// More namespaces agents may never change, on this context only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_namespaces: Vec<String>,
}

/// Where a context points: its cluster's server and its user. Tags are
/// bound to it, so a context repointed at another cluster doesn't keep
/// them. Never holds a credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Fingerprint {
    pub server: String,
    pub user: String,
}

/// What Capstan knows about one context, from the file and the heuristics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Tagging {
    pub tags: Vec<String>,
    pub prod: bool,
    /// Why it is prod, when it is (`tagged prod`, `the name contains
    /// "prod"`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prod_reason: Option<String>,
    /// The file has an entry for the context, but it was written for
    /// another server or user: its tags don't apply.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    /// Every namespace agents may never change on the context.
    pub protected_namespaces: Vec<String>,
}

/// Why the file can't be used.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("can't read {0}: {1}")]
    Read(PathBuf, std::io::Error),
    #[error("{0} is not valid: {1}")]
    Parse(PathBuf, String),
    #[error("can't write {0}: {1}")]
    Write(PathBuf, std::io::Error),
    #[error("Capstan has no config file here (no config directory; set CAPSTAN_CONFIG)")]
    NoPath,
}

/// The user's `capstan.toml` (`$CAPSTAN_CONFIG`, else `<config
/// dir>/capstan/capstan.toml`), read on every use so the daemon sees what
/// `capstan tag` wrote.
#[derive(Debug, Clone, Default)]
pub struct ConfigStore {
    path: Option<PathBuf>,
}

impl ConfigStore {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self { path }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The file's contents; a missing file is an empty one.
    pub fn load(&self) -> Result<ConfigFile, ConfigError> {
        let Some(path) = &self.path else {
            return Ok(ConfigFile::default());
        };
        match std::fs::read_to_string(path) {
            Ok(text) => {
                toml::from_str(&text).map_err(|e| ConfigError::Parse(path.clone(), e.to_string()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ConfigFile::default()),
            Err(e) => Err(ConfigError::Read(path.clone(), e)),
        }
    }

    /// Sets `context`'s tags (and, when given, its protected namespaces),
    /// bound to `fingerprint`, keeping the rest of the file (comments
    /// included) as it is.
    pub fn set_context(
        &self,
        context: &str,
        fingerprint: &Fingerprint,
        tags: &[String],
        protected: Option<&[String]>,
    ) -> Result<(), ConfigError> {
        let path = self.path.as_ref().ok_or(ConfigError::NoPath)?;
        // Refuse to rewrite a file that doesn't parse: the user's to fix.
        self.load()?;
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(ConfigError::Read(path.clone(), e)),
        };
        let mut doc: toml_edit::DocumentMut = text
            .parse()
            .map_err(|e: toml_edit::TomlError| ConfigError::Parse(path.clone(), e.to_string()))?;
        let contexts = doc
            .entry("contexts")
            .or_insert_with(|| {
                let mut t = toml_edit::Table::new();
                t.set_implicit(true);
                toml_edit::Item::Table(t)
            })
            .as_table_mut()
            .ok_or_else(|| ConfigError::Parse(path.clone(), "`contexts` is not a table".into()))?;
        let entry = contexts
            .entry(context)
            .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()))
            .as_table_mut()
            .ok_or_else(|| {
                ConfigError::Parse(path.clone(), format!("`contexts.{context}` is not a table"))
            })?;
        entry["server"] = toml_edit::value(fingerprint.server.as_str());
        entry["user"] = toml_edit::value(fingerprint.user.as_str());
        entry["tags"] = toml_edit::value(string_array(tags));
        if let Some(protected) = protected {
            if protected.is_empty() {
                entry.remove("protected_namespaces");
            } else {
                entry["protected_namespaces"] = toml_edit::value(string_array(protected));
            }
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| ConfigError::Write(path.clone(), e))?;
        }
        std::fs::write(path, doc.to_string()).map_err(|e| ConfigError::Write(path.clone(), e))
    }
}

fn string_array(items: &[String]) -> toml_edit::Array {
    items.iter().map(String::as_str).collect()
}

impl ConfigFile {
    /// What applies to the context `name` that points at `fingerprint`.
    pub fn tagging(&self, name: &str, fingerprint: &Fingerprint) -> Tagging {
        let mut protected: Vec<String> =
            DEFAULT_PROTECTED.iter().map(|s| (*s).to_owned()).collect();
        protected.extend(self.protected_namespaces.iter().cloned());
        let entry = self.contexts.get(name);
        let current =
            entry.filter(|e| e.server == fingerprint.server && e.user == fingerprint.user);
        let stale = entry.is_some() && current.is_none();
        let heuristic = prod_heuristic(name, &fingerprint.server);
        let (tags, prod_reason) = match (current, entry) {
            (Some(entry), _) => {
                protected.extend(entry.protected_namespaces.iter().cloned());
                let reason = has_prod_tag(&entry.tags).then(|| "tagged prod".to_owned());
                (entry.tags.clone(), reason)
            }
            (None, stale_entry) => {
                // Stale tags only tighten: a context once tagged prod stays
                // prod until the user tags it again.
                let reason = if stale_entry.is_some_and(|e| has_prod_tag(&e.tags)) {
                    Some("tagged prod before it was repointed (tag it again)".to_owned())
                } else if let Some(why) = heuristic {
                    Some(why)
                } else if self.unknown_is_prod {
                    Some("untagged, and unknown_is_prod is on".to_owned())
                } else {
                    None
                };
                (Vec::new(), reason)
            }
        };
        protected.sort();
        protected.dedup();
        Tagging {
            prod: prod_reason.is_some(),
            prod_reason,
            tags,
            stale,
            protected_namespaces: protected,
        }
    }
}

fn has_prod_tag(tags: &[String]) -> bool {
    tags.iter()
        .any(|t| PROD_TAGS.iter().any(|p| t.eq_ignore_ascii_case(p)))
}

/// Why a context looks like prod from its name or server URL: either
/// contains `prod` (so `production` too), case-insensitive.
pub fn prod_heuristic(name: &str, server: &str) -> Option<String> {
    if name.to_ascii_lowercase().contains("prod") {
        Some("its name contains \"prod\" (untag it with `capstan tag` if it isn't)".to_owned())
    } else if server.to_ascii_lowercase().contains("prod") {
        Some(
            "its server URL contains \"prod\" (untag it with `capstan tag` if it isn't)".to_owned(),
        )
    } else {
        None
    }
}

/// Whether `namespace` is in `protected` (entries may use `*` wildcards).
pub fn is_protected(protected: &[String], namespace: &str) -> bool {
    protected
        .iter()
        .any(|p| windlass_core::policy::wildcard_matches(p, namespace))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn fp(server: &str) -> Fingerprint {
        Fingerprint {
            server: server.into(),
            user: "u".into(),
        }
    }

    #[test]
    fn heuristics_tags_and_stale_entries() {
        let mut file = ConfigFile::default();
        let dev = fp("https://dev:6443");
        assert!(!file.tagging("kind-dev", &dev).prod);
        assert!(file.tagging("eks-production", &dev).prod);
        assert!(file.tagging("x", &fp("https://prod.example:443")).prod);

        // Untagged by the user: not prod while it points at the same place.
        file.contexts.insert(
            "eks-production".into(),
            ContextEntry {
                server: dev.server.clone(),
                user: dev.user.clone(),
                tags: vec![],
                protected_namespaces: vec!["payments".into()],
            },
        );
        let t = file.tagging("eks-production", &dev);
        assert!(!t.prod && !t.stale);
        assert!(t.protected_namespaces.contains(&"payments".into()));
        // Repointed: the untag no longer applies.
        let t = file.tagging("eks-production", &fp("https://other:6443"));
        assert!(t.prod && t.stale);
        assert!(!t.protected_namespaces.contains(&"payments".into()));

        // Tagged prod, then repointed somewhere with an innocent name.
        file.contexts.insert(
            "shop".into(),
            ContextEntry {
                server: dev.server.clone(),
                user: dev.user.clone(),
                tags: vec!["prod".into()],
                protected_namespaces: vec![],
            },
        );
        assert!(file.tagging("shop", &dev).prod);
        let t = file.tagging("shop", &fp("https://new:6443"));
        assert!(t.prod && t.stale, "stale prod tags still tighten");

        file.unknown_is_prod = true;
        assert!(file.tagging("anything", &dev).prod);
    }

    #[test]
    fn set_context_keeps_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capstan.toml");
        std::fs::write(&path, "# mine\nprotected_namespaces = [\"cert-manager\"]\n").unwrap();
        let store = ConfigStore::new(Some(path.clone()));
        store
            .set_context("kind-dev", &fp("https://dev"), &["dev".into()], None)
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# mine\n"), "{text}");
        let file = store.load().unwrap();
        assert_eq!(file.contexts["kind-dev"].tags, ["dev"]);
        assert_eq!(file.protected_namespaces, ["cert-manager"]);
    }
}
