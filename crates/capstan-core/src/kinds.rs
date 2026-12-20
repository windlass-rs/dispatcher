//! Kinds: what `pods`, `deploy` or `Deployment` mean, and where their API
//! lives.
//!
//! The core kinds are built in (no discovery round trip, and the same
//! answer from a fake API in tests). Any other kind (CRDs) is found through
//! the cluster's discovery, by kind, plural or `plural.group`.

use kube::api::{ApiResource, GroupVersionKind};
use kube::discovery::{Discovery, Scope};

/// A built-in kind.
#[derive(Debug, Clone, Copy)]
pub struct KindDef {
    pub kind: &'static str,
    pub group: &'static str,
    pub version: &'static str,
    pub plural: &'static str,
    pub namespaced: bool,
    pub aliases: &'static [&'static str],
}

const fn k(
    kind: &'static str,
    group: &'static str,
    version: &'static str,
    plural: &'static str,
    namespaced: bool,
    aliases: &'static [&'static str],
) -> KindDef {
    KindDef {
        kind,
        group,
        version,
        plural,
        namespaced,
        aliases,
    }
}

/// The kinds Capstan knows without asking the cluster.
pub const BUILTIN: &[KindDef] = &[
    k("Pod", "", "v1", "pods", true, &["po", "pod"]),
    k(
        "Deployment",
        "apps",
        "v1",
        "deployments",
        true,
        &["deploy", "deployment"],
    ),
    k(
        "StatefulSet",
        "apps",
        "v1",
        "statefulsets",
        true,
        &["sts", "statefulset"],
    ),
    k(
        "DaemonSet",
        "apps",
        "v1",
        "daemonsets",
        true,
        &["ds", "daemonset"],
    ),
    k(
        "ReplicaSet",
        "apps",
        "v1",
        "replicasets",
        true,
        &["rs", "replicaset"],
    ),
    k("Job", "batch", "v1", "jobs", true, &["job"]),
    k(
        "CronJob",
        "batch",
        "v1",
        "cronjobs",
        true,
        &["cj", "cronjob"],
    ),
    k("Service", "", "v1", "services", true, &["svc", "service"]),
    k(
        "Ingress",
        "networking.k8s.io",
        "v1",
        "ingresses",
        true,
        &["ing", "ingress"],
    ),
    k(
        "ConfigMap",
        "",
        "v1",
        "configmaps",
        true,
        &["cm", "configmap"],
    ),
    k("Secret", "", "v1", "secrets", true, &["secret"]),
    k(
        "ServiceAccount",
        "",
        "v1",
        "serviceaccounts",
        true,
        &["sa", "serviceaccount"],
    ),
    k(
        "PersistentVolumeClaim",
        "",
        "v1",
        "persistentvolumeclaims",
        true,
        &["pvc"],
    ),
    k(
        "PersistentVolume",
        "",
        "v1",
        "persistentvolumes",
        false,
        &["pv"],
    ),
    k("Event", "", "v1", "events", true, &["ev", "event"]),
    k(
        "Namespace",
        "",
        "v1",
        "namespaces",
        false,
        &["ns", "namespace"],
    ),
    k("Node", "", "v1", "nodes", false, &["no", "node"]),
    k(
        "ControllerRevision",
        "apps",
        "v1",
        "controllerrevisions",
        true,
        &["controllerrevision"],
    ),
    k(
        "HorizontalPodAutoscaler",
        "autoscaling",
        "v2",
        "horizontalpodautoscalers",
        true,
        &["hpa"],
    ),
];

/// A kind resolved to its API.
#[derive(Debug, Clone)]
pub struct KindRef {
    pub resource: ApiResource,
    pub namespaced: bool,
}

impl KindRef {
    fn of(def: &KindDef) -> Self {
        let gvk = GroupVersionKind::gvk(def.group, def.version, def.kind);
        Self {
            resource: ApiResource::from_gvk_with_plural(&gvk, def.plural),
            namespaced: def.namespaced,
        }
    }

    pub fn kind(&self) -> &str {
        &self.resource.kind
    }

    /// `deployments.apps`, `pods`.
    pub fn qualified(&self) -> String {
        if self.resource.group.is_empty() {
            self.resource.plural.clone()
        } else {
            format!("{}.{}", self.resource.plural, self.resource.group)
        }
    }
}

/// The built-in kind `name` names (`pods`, `po`, `Pod`, `deployments.apps`).
pub fn builtin(name: &str) -> Option<KindRef> {
    let lower = name.trim().to_ascii_lowercase();
    let (plain, group) = match lower.split_once('.') {
        Some((p, g)) => (p.to_owned(), Some(g.to_owned())),
        None => (lower.clone(), None),
    };
    BUILTIN
        .iter()
        .find(|d| {
            let named = d.kind.eq_ignore_ascii_case(&plain)
                || d.plural == plain
                || d.aliases.contains(&plain.as_str());
            named && group.as_deref().is_none_or(|g| g == d.group)
        })
        .map(KindRef::of)
}

/// The built-in kind with this `apiVersion` and `kind` (from a manifest).
pub fn builtin_gvk(api_version: &str, kind: &str) -> Option<KindRef> {
    let (group, version) = match api_version.split_once('/') {
        Some((g, v)) => (g, v),
        None => ("", api_version),
    };
    BUILTIN
        .iter()
        .find(|d| d.kind == kind && d.group == group && d.version == version)
        .map(KindRef::of)
}

/// Why a kind can't be found.
#[derive(Debug, thiserror::Error)]
pub enum KindError {
    #[error("unknown kind {0:?}: not a built-in kind, and the cluster's discovery doesn't list it")]
    Unknown(String),
    #[error("can't list the cluster's kinds: {0}")]
    Discovery(String),
}

/// The kind `name` names: built in, else through discovery (any kind,
/// plural or `plural.group` the cluster serves).
pub async fn resolve(client: &kube::Client, name: &str) -> Result<KindRef, KindError> {
    if let Some(found) = builtin(name) {
        return Ok(found);
    }
    let lower = name.trim().to_ascii_lowercase();
    let (plain, group) = match lower.split_once('.') {
        Some((p, g)) => (p.to_owned(), Some(g.to_owned())),
        None => (lower.clone(), None),
    };
    let discovery = Discovery::new(client.clone())
        .run()
        .await
        .map_err(|e| KindError::Discovery(e.to_string()))?;
    for g in discovery.groups() {
        if group.as_deref().is_some_and(|want| want != g.name()) {
            continue;
        }
        for (ar, caps) in g.recommended_resources() {
            if ar.kind.eq_ignore_ascii_case(&plain) || ar.plural == plain {
                return Ok(KindRef {
                    namespaced: caps.scope == Scope::Namespaced,
                    resource: ar,
                });
            }
        }
    }
    Err(KindError::Unknown(name.to_owned()))
}

/// The kind of a manifest object: built in, else the cluster's
/// `apiVersion` (one discovery request).
pub async fn resolve_gvk(
    client: &kube::Client,
    api_version: &str,
    kind: &str,
) -> Result<KindRef, KindError> {
    if let Some(found) = builtin_gvk(api_version, kind) {
        return Ok(found);
    }
    let (group, version) = match api_version.split_once('/') {
        Some((g, v)) => (g, v),
        None => ("", api_version),
    };
    let gvk = GroupVersionKind::gvk(group, version, kind);
    kube::discovery::pinned_kind(client, &gvk)
        .await
        .map(|(ar, caps)| KindRef {
            namespaced: caps.scope == Scope::Namespaced,
            resource: ar,
        })
        .map_err(|_| KindError::Unknown(format!("{api_version}/{kind}")))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn names_and_aliases() {
        for name in ["deploy", "Deployment", "deployments", "deployments.apps"] {
            assert_eq!(builtin(name).unwrap().kind(), "Deployment", "{name}");
        }
        assert!(builtin("deployments.batch").is_none());
        assert_eq!(builtin("po").unwrap().qualified(), "pods");
        assert!(!builtin("ns").unwrap().namespaced);
        assert_eq!(
            builtin_gvk("apps/v1", "StatefulSet")
                .unwrap()
                .resource
                .plural,
            "statefulsets"
        );
        assert!(builtin_gvk("v1", "Deployment").is_none());
    }
}
