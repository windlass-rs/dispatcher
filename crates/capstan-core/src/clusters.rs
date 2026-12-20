//! The user's kubeconfig and a Kubernetes client per context.
//!
//! The kubeconfig stays the source of truth for clusters and credentials:
//! it is read (from `$KUBECONFIG`, else `~/.kube/config`) on every call,
//! and Capstan never copies a token or key anywhere. Clients (exec-plugin
//! tokens included) live in memory only, keyed by everything the
//! kubeconfig says about their context, so an edited kubeconfig gets a new
//! client.
//!
//! Nothing here implements `Debug` with a credential in it: [`Clusters`]
//! shows only its paths, [`ContextInfo`] holds no secret.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use kube::config::{KubeConfigOptions, Kubeconfig};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::config::Fingerprint;

/// One kubeconfig context, without its credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextInfo {
    pub name: String,
    /// The kubeconfig cluster entry it uses.
    pub cluster: String,
    /// That cluster's server URL.
    pub server: String,
    /// The kubeconfig user entry it uses (a name, never a credential).
    pub user: String,
    /// The context's default namespace, if it sets one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// It is the kubeconfig's current context.
    pub current: bool,
}

impl ContextInfo {
    /// Where the context points ([`Fingerprint`]).
    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint {
            server: self.server.clone(),
            user: self.user.clone(),
        }
    }

    /// The namespace calls that name none use: the context's, else
    /// `default`.
    pub fn default_namespace(&self) -> &str {
        self.namespace.as_deref().unwrap_or("default")
    }

    /// The server's host (and port), for prompts.
    pub fn host(&self) -> &str {
        let rest = self
            .server
            .split_once("://")
            .map_or(self.server.as_str(), |(_, r)| r);
        rest.split('/').next().unwrap_or(rest)
    }
}

/// Every context, and which one is current.
#[derive(Debug, Clone, Default)]
pub struct Contexts {
    pub current: Option<String>,
    pub contexts: Vec<ContextInfo>,
}

/// Why a kubeconfig or a client can't be had.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ClusterError {
    #[error("can't read the kubeconfig: {0}")]
    Kubeconfig(String),
    #[error("no context named {name:?} in the kubeconfig{}", known(.available))]
    NoContext {
        name: String,
        available: Vec<String>,
    },
    #[error("can't connect to context {0:?}: {1}")]
    Client(String, String),
}

fn known(available: &[String]) -> String {
    if available.is_empty() {
        " (it has no contexts)".to_owned()
    } else {
        format!(" (it has {})", available.join(", "))
    }
}

/// The kubeconfig and the clients made from it. Shared by every action.
pub struct Clusters {
    /// Explicit kubeconfig files (tests, `--kubeconfig`); `None`:
    /// `$KUBECONFIG`, else `~/.kube/config`.
    paths: Option<Vec<PathBuf>>,
    timeout: Duration,
    clients: Mutex<HashMap<String, (u64, kube::Client)>>,
}

impl std::fmt::Debug for Clusters {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Clusters")
            .field("paths", &self.paths)
            .finish_non_exhaustive()
    }
}

impl Default for Clusters {
    fn default() -> Self {
        Self::from_env()
    }
}

impl Clusters {
    /// The kubeconfig kubectl would use: `$KUBECONFIG` (files merged), else
    /// `~/.kube/config`.
    pub fn from_env() -> Self {
        Self {
            paths: None,
            timeout: Duration::from_secs(30),
            clients: Mutex::new(HashMap::new()),
        }
    }

    /// These kubeconfig files, merged as kubectl merges `$KUBECONFIG`.
    pub fn at(paths: Vec<PathBuf>) -> Self {
        Self {
            paths: Some(paths),
            ..Self::from_env()
        }
    }

    /// How long one request may take (default 30 s).
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The files read, for people: the explicit ones, else `$KUBECONFIG`'s,
    /// else `~/.kube/config`.
    pub fn sources(&self) -> Vec<PathBuf> {
        if let Some(paths) = &self.paths {
            return paths.clone();
        }
        match std::env::var_os("KUBECONFIG") {
            Some(value) if !value.is_empty() => std::env::split_paths(&value)
                .filter(|p| !p.as_os_str().is_empty())
                .collect(),
            _ => std::env::home_dir()
                .map(|h| vec![h.join(".kube").join("config")])
                .unwrap_or_default(),
        }
    }

    fn load(&self) -> Result<Kubeconfig, ClusterError> {
        let result = match &self.paths {
            Some(paths) => paths.iter().try_fold(Kubeconfig::default(), |merged, p| {
                Kubeconfig::read_from(p).and_then(|c| merged.merge(c))
            }),
            None => Kubeconfig::read(),
        };
        result.map_err(|e| ClusterError::Kubeconfig(e.to_string()))
    }

    /// Every context of the kubeconfig. No kubeconfig at all is no context.
    pub fn contexts(&self) -> Result<Contexts, ClusterError> {
        let sources = self.sources();
        if self.paths.is_none() && sources.iter().all(|p| !p.exists()) {
            return Ok(Contexts::default());
        }
        let config = self.load()?;
        Ok(Self::list(&config))
    }

    fn list(config: &Kubeconfig) -> Contexts {
        let current = config.current_context.clone();
        let contexts = config
            .contexts
            .iter()
            .map(|named| {
                let context = named.context.as_ref();
                let cluster = context.map(|c| c.cluster.clone()).unwrap_or_default();
                let server = config
                    .clusters
                    .iter()
                    .find(|c| c.name == cluster)
                    .and_then(|c| c.cluster.as_ref())
                    .and_then(|c| c.server.clone())
                    .unwrap_or_default();
                ContextInfo {
                    name: named.name.clone(),
                    server,
                    cluster,
                    user: context.and_then(|c| c.user.clone()).unwrap_or_default(),
                    namespace: context.and_then(|c| c.namespace.clone()),
                    current: current.as_deref() == Some(named.name.as_str()),
                }
            })
            .collect();
        Contexts { current, contexts }
    }

    /// The context `name`.
    pub fn context(&self, name: &str) -> Result<ContextInfo, ClusterError> {
        let all = self.contexts()?;
        all.contexts
            .iter()
            .find(|c| c.name == name)
            .cloned()
            .ok_or_else(|| ClusterError::NoContext {
                name: name.to_owned(),
                available: all.contexts.iter().map(|c| c.name.clone()).collect(),
            })
    }

    /// A client for the context `name`, made from the kubeconfig as it is
    /// now (a cached one while its entries are unchanged).
    pub async fn client(&self, name: &str) -> Result<kube::Client, ClusterError> {
        let config = self.load()?;
        let key = entries_hash(&config, name).ok_or_else(|| ClusterError::NoContext {
            name: name.to_owned(),
            available: config.contexts.iter().map(|c| c.name.clone()).collect(),
        })?;
        if let Some((hash, client)) = self.lock().get(name)
            && *hash == key
        {
            return Ok(client.clone());
        }
        let options = KubeConfigOptions {
            context: Some(name.to_owned()),
            ..KubeConfigOptions::default()
        };
        let fail = |e: String| ClusterError::Client(name.to_owned(), e);
        let mut cfg = kube::Config::from_custom_kubeconfig(config, &options)
            .await
            .map_err(|e| fail(e.to_string()))?;
        cfg.connect_timeout = Some(self.timeout.min(Duration::from_secs(10)));
        cfg.read_timeout = Some(self.timeout);
        cfg.write_timeout = Some(self.timeout);
        let client = kube::Client::try_from(cfg).map_err(|e| fail(e.to_string()))?;
        self.lock().insert(name.to_owned(), (key, client.clone()));
        Ok(client)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, (u64, kube::Client)>> {
        // A map insert or lookup; nothing is left half-done.
        self.clients.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A hash of everything the kubeconfig says about the context `name` (its
/// cluster and user entries included), to tell an edited one. Kept in
/// memory only.
fn entries_hash(config: &Kubeconfig, name: &str) -> Option<u64> {
    let context = config.contexts.iter().find(|c| c.name == name)?;
    let inner = context.context.as_ref();
    let cluster = inner.and_then(|c| config.clusters.iter().find(|n| n.name == c.cluster));
    let user = inner
        .and_then(|c| c.user.as_ref())
        .and_then(|u| config.auth_infos.iter().find(|n| &n.name == u));
    let text = serde_json::to_string(&(context, cluster, user)).ok()?;
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    Some(hasher.finish())
}
