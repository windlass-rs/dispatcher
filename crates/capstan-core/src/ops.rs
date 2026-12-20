//! What Capstan does to a cluster, shared by the actions and the policy's
//! resolver (which previews a change before anyone is asked about it).
//! Every object that comes back is masked before it leaves this module's
//! callers ([`crate::mask`]).

use std::time::{SystemTime, UNIX_EPOCH};

use kube::api::{Api, DeleteParams, DynamicObject, ListParams, Patch, PatchParams, PostParams};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use windlass_core::action::ActionError;

use crate::clusters::{ClusterError, Clusters, ContextInfo};
use crate::diff::{self, Diff};
use crate::kinds::{self, KindError, KindRef};
use crate::mask;

/// The field manager of Capstan's server-side applies.
pub const FIELD_MANAGER: &str = "capstan";

/// A context and a client for it.
#[derive(Clone)]
pub struct Conn {
    pub info: ContextInfo,
    pub client: kube::Client,
}

impl std::fmt::Debug for Conn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Conn")
            .field("context", &self.info.name)
            .finish_non_exhaustive()
    }
}

impl Conn {
    pub async fn open(clusters: &Clusters, context: &str) -> Result<Self, ActionError> {
        let info = clusters.context(context).map_err(cluster_error)?;
        let client = clusters.client(context).await.map_err(cluster_error)?;
        Ok(Self { info, client })
    }

    /// The API of `kind` in `namespace` (ignored for cluster-scoped kinds;
    /// `None`: every namespace).
    pub fn api(&self, kind: &KindRef, namespace: Option<&str>) -> Api<DynamicObject> {
        match (kind.namespaced, namespace) {
            (true, Some(ns)) => Api::namespaced_with(self.client.clone(), ns, &kind.resource),
            _ => Api::all_with(self.client.clone(), &kind.resource),
        }
    }

    pub async fn kind(&self, name: &str) -> Result<KindRef, ActionError> {
        kinds::resolve(&self.client, name).await.map_err(kind_error)
    }
}

pub fn cluster_error(e: ClusterError) -> ActionError {
    match e {
        ClusterError::NoContext { .. } => ActionError::not_found(e.to_string()),
        ClusterError::Kubeconfig(_) => ActionError::failed(e.to_string()),
        ClusterError::Client(..) => ActionError::transport(e.to_string()),
    }
}

pub fn kind_error(e: KindError) -> ActionError {
    match e {
        KindError::Unknown(_) => ActionError::invalid_input(e.to_string()),
        KindError::Discovery(_) => ActionError::transport(e.to_string()),
    }
}

/// A Kubernetes API error in words: 404s are `not_found`, 403s say RBAC
/// refused (Capstan never retries them), 409s are conflicts.
pub fn kube_error(e: kube::Error) -> ActionError {
    match e {
        kube::Error::Api(status) => {
            let message = if status.message.is_empty() {
                status.reason.clone()
            } else {
                status.message.clone()
            };
            let details = json!({ "status": status.code, "reason": status.reason });
            let err = match status.code {
                404 => ActionError::not_found(message),
                403 => {
                    ActionError::failed(format!("the cluster's RBAC refused it (403): {message}"))
                }
                409 => ActionError::conflict(message),
                400 | 422 => ActionError::invalid_input(message),
                _ => ActionError::failed(message),
            };
            err.with_details(details)
        }
        other => ActionError::transport(other.to_string()),
    }
}

/// An object as JSON, without managed fields, masked.
pub fn shown(object: &DynamicObject) -> Value {
    let mut v = serde_json::to_value(object).unwrap_or(Value::Null);
    mask::strip_noise(&mut v);
    mask::mask(&mut v);
    v
}

/// One object of a manifest, placed: its kind's API, namespace and name.
#[derive(Debug, Clone)]
pub struct Planned {
    pub kind: KindRef,
    pub namespace: Option<String>,
    pub name: String,
    pub object: Value,
}

impl Planned {
    /// `deployment/api`.
    pub fn label(&self) -> String {
        format!("{}/{}", self.kind.kind().to_ascii_lowercase(), self.name)
    }

    /// `shop/deployment/api`, or `namespace/shop` for cluster-scoped ones.
    pub fn path(&self) -> String {
        match &self.namespace {
            Some(ns) => format!("{ns}/{}", self.label()),
            None => self.label(),
        }
    }
}

/// What applying an object does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Create,
    Update,
    Unchanged,
}

/// One object of an apply or a diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ObjectChange {
    pub kind: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    pub operation: Operation,
    /// Diff lines added and removed.
    pub added: usize,
    pub removed: usize,
    /// Fields this apply takes over from other field managers (the
    /// server-side apply conflicts it forces; see `resource.apply`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub takes_over: Vec<Takeover>,
}

/// Fields of an object another field manager owned, which an apply takes
/// over (`kubectl apply --server-side --force-conflicts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Takeover {
    /// Who owned them: `kubectl-create`, `kubectl-client-side-apply`,
    /// `helm`, a controller...
    pub manager: String,
    /// `.data.feature_x`, `.spec.replicas`.
    pub fields: Vec<String>,
}

/// The live version of an object when its apply was previewed: the
/// precondition of the apply that follows (what is applied is what was
/// shown).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// [`Planned::path`].
    pub path: String,
    /// Its resourceVersion; `None`: it didn't exist.
    pub version: Option<String>,
}

/// What an apply would do, or did.
#[derive(Debug, Clone, Default)]
pub struct Preview {
    pub objects: Vec<ObjectChange>,
    /// The unified diff of every object (Secret values masked).
    pub diff: Diff,
    /// Every object's live version when it was diffed.
    pub seen: Vec<Seen>,
}

impl Preview {
    /// `create deployment/api, update configmap/cfg: +12 −4 lines`.
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        for op in [Operation::Create, Operation::Update, Operation::Unchanged] {
            let names: Vec<String> = self
                .objects
                .iter()
                .filter(|o| o.operation == op)
                .map(|o| format!("{}/{}", o.kind.to_ascii_lowercase(), o.name))
                .collect();
            if names.is_empty() {
                continue;
            }
            let word = match op {
                Operation::Create => "create",
                Operation::Update => "update",
                Operation::Unchanged => "unchanged:",
            };
            let shown = if names.len() > 4 {
                format!("{} and {} more", names[..4].join(", "), names.len() - 4)
            } else {
                names.join(", ")
            };
            parts.push(format!("{word} {shown}"));
        }
        let mut summary = format!("{}: {}", parts.join("; "), self.diff.summary());
        let takeovers: Vec<String> = self
            .objects
            .iter()
            .flat_map(|o| {
                o.takes_over.iter().map(move |t| {
                    let fields = if t.fields.len() > 4 {
                        format!(
                            "{} and {} more",
                            t.fields[..4].join(", "),
                            t.fields.len() - 4
                        )
                    } else {
                        t.fields.join(", ")
                    };
                    format!(
                        "{fields} of {}/{} from {}",
                        o.kind.to_ascii_lowercase(),
                        o.name,
                        t.manager
                    )
                })
            })
            .collect();
        if !takeovers.is_empty() {
            summary.push_str("; takes over ");
            summary.push_str(&takeovers.join("; "));
        }
        summary
    }
}

impl Preview {
    /// What the change is, for comparing two previews of one manifest:
    /// the summary (with the fields taken over) and the diff's changed
    /// lines (not its context, which other writers may move).
    pub fn changes(&self) -> String {
        let mut out = self.summary();
        for line in self.diff.text.lines() {
            let changed = (line.starts_with('+') && !line.starts_with("+++"))
                || (line.starts_with('-') && !line.starts_with("---"));
            if changed {
                out.push('\n');
                out.push_str(line);
            }
        }
        out
    }
}

/// The fields a server-side apply conflict names, from the API server's
/// message (`Apply failed with 1 conflict: conflict with "kubectl-create"
/// using v1: .data.a`, or per manager `conflicts with "helm" using v1:`
/// and `- .field` lines). `None`: not an apply conflict.
pub fn takeovers(message: &str) -> Option<Vec<Takeover>> {
    let rest = message.strip_prefix("Apply failed with ")?;
    let (_, rest) = rest.split_once(": ")?;
    let mut out: Vec<Takeover> = Vec::new();
    for line in rest.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(field) = line.strip_prefix("- ") {
            out.last_mut()?.fields.push(field.trim().to_owned());
            continue;
        }
        let start = line.find("with \"")? + "with \"".len();
        let end = start + line[start..].find('"')?;
        let fields = line[end + 1..]
            .split_once(": ")
            .map(|(_, f)| vec![f.trim().to_owned()])
            .unwrap_or_default();
        out.push(Takeover {
            manager: line[start..end].to_owned(),
            fields,
        });
    }
    (!out.is_empty()).then_some(out)
}

/// Places a manifest's objects: their kinds (built in, else the cluster's
/// discovery), namespaces (the object's, else `namespace`) and names.
pub async fn place(
    conn: &Conn,
    docs: Vec<Value>,
    namespace: &str,
) -> Result<Vec<Planned>, ActionError> {
    if docs.is_empty() {
        return Err(ActionError::invalid_input("the manifest has no objects"));
    }
    let mut out = Vec::new();
    for mut object in docs {
        let api_version = str_at(&object, "/apiVersion")
            .ok_or_else(|| ActionError::invalid_input("an object has no apiVersion"))?;
        let kind_name = str_at(&object, "/kind")
            .ok_or_else(|| ActionError::invalid_input("an object has no kind"))?;
        let name = str_at(&object, "/metadata/name").ok_or_else(|| {
            ActionError::invalid_input(format!("a {kind_name} has no metadata.name"))
        })?;
        let kind = kinds::resolve_gvk(&conn.client, &api_version, &kind_name)
            .await
            .map_err(kind_error)?;
        let ns = if kind.namespaced {
            let ns = str_at(&object, "/metadata/namespace").unwrap_or_else(|| namespace.to_owned());
            if let Some(meta) = object.get_mut("metadata").and_then(Value::as_object_mut) {
                meta.insert("namespace".into(), Value::String(ns.clone()));
            }
            Some(ns)
        } else {
            None
        };
        out.push(Planned {
            kind,
            namespace: ns,
            name,
            object,
        });
    }
    // Namespaces first, as their objects need them (stable otherwise).
    out.sort_by_key(|p| p.kind.kind() != "Namespace");
    Ok(out)
}

fn str_at(v: &Value, pointer: &str) -> Option<String> {
    v.pointer(pointer)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Server-side applies `planned` (a dry run unless `commit`), and diffs
/// each result against the live object.
///
/// Fields another field manager owns (`kubectl create`, Helm, a
/// controller) are taken over, as `kubectl apply --server-side
/// --force-conflicts` does: an apply that conflicts is sent again with
/// `force`, and the fields it takes over are listed in the result (and
/// its summary). Both the dry run and the apply do this, so the preview
/// shows what the apply will change. With `seen` (the versions of an
/// approved preview), each object must still be at the version that was
/// diffed: its resourceVersion is sent as the apply's precondition, so a
/// change in between is a conflict rather than an apply nobody saw.
pub async fn apply(
    conn: &Conn,
    planned: &[Planned],
    commit: bool,
    seen: Option<&[Seen]>,
) -> Result<Preview, ActionError> {
    let mut params = PatchParams::apply(FIELD_MANAGER);
    if !commit {
        params = params.dry_run();
    }
    let forced = params.clone().force();
    let mut preview = Preview::default();
    let mut text = String::new();
    for p in planned {
        let api = conn.api(&p.kind, p.namespace.as_deref());
        let live = api.get_opt(&p.name).await.map_err(kube_error)?;
        let version = live
            .as_ref()
            .and_then(|l| l.metadata.resource_version.clone());
        let mut object = p.object.clone();
        let pin = seen.and_then(|s| s.iter().find(|s| s.path == p.path()));
        if let Some(pin) = pin {
            if pin.version != version {
                return Err(changed(p));
            }
            if let (Some(v), Some(meta)) = (
                &pin.version,
                object.get_mut("metadata").and_then(Value::as_object_mut),
            ) {
                meta.insert("resourceVersion".into(), Value::String(v.clone()));
            }
        }
        let patch = Patch::Apply(&object);
        let mut takes_over = Vec::new();
        let result = match api.patch(&p.name, &params, &patch).await {
            Ok(result) => Ok(result),
            Err(kube::Error::Api(status)) if status.code == 409 => {
                match takeovers(&status.message) {
                    Some(found) => {
                        takes_over = found;
                        api.patch(&p.name, &forced, &patch).await
                    }
                    None => Err(kube::Error::Api(status)),
                }
            }
            Err(e) => Err(e),
        };
        let result = match result {
            Ok(result) => serde_json::to_value(&result).unwrap_or(Value::Null),
            // A dry run can't place an object in a namespace the same
            // manifest creates: show it as written.
            Err(kube::Error::Api(status))
                if !commit && status.code == 404 && creates_namespace(planned, p) =>
            {
                p.object.clone()
            }
            Err(kube::Error::Api(status)) if pin.is_some() && status.code == 409 => {
                return Err(changed(p));
            }
            Err(e) => return Err(kube_error(e)),
        };
        let mut before = live
            .as_ref()
            .map(|l| diff::prune(&serde_json::to_value(l).unwrap_or(Value::Null)));
        let mut after = diff::prune(&result);
        mask::mask_pair(before.as_mut(), &mut after);
        let d = diff::unified(before.as_ref(), Some(&after), &p.path());
        text.push_str(&d.text);
        preview.diff.added += d.added;
        preview.diff.removed += d.removed;
        preview.seen.push(Seen {
            path: p.path(),
            version,
        });
        preview.objects.push(ObjectChange {
            kind: p.kind.kind().to_owned(),
            name: p.name.clone(),
            namespace: p.namespace.clone(),
            operation: match (&live, d.added + d.removed) {
                (None, _) => Operation::Create,
                (Some(_), 0) => Operation::Unchanged,
                (Some(_), _) => Operation::Update,
            },
            added: d.added,
            removed: d.removed,
            takes_over,
        });
    }
    preview.diff.text = text;
    Ok(preview)
}

/// `p` changed (or appeared, or went) since its diff was shown.
fn changed(p: &Planned) -> ActionError {
    ActionError::conflict(format!(
        "{} changed since its diff was shown; dry-run and apply again",
        p.path()
    ))
}

/// Whether `p`'s namespace is one `planned` creates (and doesn't exist
/// yet, since a dry run failed on it).
fn creates_namespace(planned: &[Planned], p: &Planned) -> bool {
    p.namespace.as_ref().is_some_and(|ns| {
        planned
            .iter()
            .any(|o| o.kind.kind() == "Namespace" && &o.name == ns)
    })
}

/// The names of the objects of `kind` in `namespace` that `selector`
/// matches.
pub async fn matching(
    conn: &Conn,
    kind: &KindRef,
    namespace: Option<&str>,
    selector: &str,
) -> Result<Vec<String>, ActionError> {
    let list = conn
        .api(kind, namespace)
        .list(&ListParams::default().labels(selector))
        .await
        .map_err(kube_error)?;
    Ok(list
        .items
        .iter()
        .filter_map(|o| o.metadata.name.clone())
        .collect())
}

/// Deletes the named objects; returns those that existed.
pub async fn delete(
    conn: &Conn,
    kind: &KindRef,
    namespace: Option<&str>,
    names: &[String],
) -> Result<Vec<String>, ActionError> {
    let api = conn.api(kind, namespace);
    let mut deleted = Vec::new();
    for name in names {
        if api
            .delete_opt(name, &DeleteParams::default())
            .await
            .map_err(kube_error)?
            .is_some()
        {
            deleted.push(name.clone());
        }
    }
    Ok(deleted)
}

/// The kinds `workload.scale` takes.
pub const SCALABLE: &[&str] = &["Deployment", "StatefulSet", "ReplicaSet"];
/// The kinds `workload.restart` takes.
pub const RESTARTABLE: &[&str] = &["Deployment", "StatefulSet", "DaemonSet"];

/// A workload kind among `allowed`.
pub async fn workload_kind(
    conn: &Conn,
    name: &str,
    allowed: &[&str],
) -> Result<KindRef, ActionError> {
    let kind = conn.kind(name).await?;
    if allowed.contains(&kind.kind()) {
        Ok(kind)
    } else {
        Err(ActionError::invalid_input(format!(
            "{} is not one of {}",
            kind.kind(),
            allowed.join(", ")
        )))
    }
}

/// The current replica count (the scale subresource).
pub async fn replicas(
    conn: &Conn,
    kind: &KindRef,
    namespace: &str,
    name: &str,
) -> Result<i32, ActionError> {
    let scale = conn
        .api(kind, Some(namespace))
        .get_scale(name)
        .await
        .map_err(kube_error)?;
    Ok(scale.spec.and_then(|s| s.replicas).unwrap_or(0))
}

pub async fn scale(
    conn: &Conn,
    kind: &KindRef,
    namespace: &str,
    name: &str,
    replicas: i32,
) -> Result<(), ActionError> {
    conn.api(kind, Some(namespace))
        .patch_scale(
            name,
            &PatchParams::default(),
            &Patch::Merge(json!({ "spec": { "replicas": replicas } })),
        )
        .await
        .map_err(kube_error)?;
    Ok(())
}

/// `kubectl rollout restart`: a new pod-template annotation.
pub async fn restart(
    conn: &Conn,
    kind: &KindRef,
    namespace: &str,
    name: &str,
) -> Result<String, ActionError> {
    let at = now_rfc3339();
    let patch = json!({ "spec": { "template": { "metadata": { "annotations": {
        "kubectl.kubernetes.io/restartedAt": at,
    }}}}});
    conn.api(kind, Some(namespace))
        .patch(name, &PatchParams::default(), &Patch::Merge(&patch))
        .await
        .map_err(kube_error)?;
    Ok(at)
}

/// `2024-05-01T12:00:00Z`, now.
pub fn now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

const REVISION: &str = "deployment.kubernetes.io/revision";

/// What `rollout.undo` would do to a Deployment.
#[derive(Debug, Clone)]
pub struct UndoPlan {
    pub from_revision: u64,
    pub to_revision: u64,
    pub from_images: String,
    pub to_images: String,
    /// The pod template to restore.
    template: Value,
}

impl UndoPlan {
    /// `revision 3 → 2, images api:1.43 → api:1.42`.
    pub fn summary(&self) -> String {
        let images = if self.from_images == self.to_images {
            String::new()
        } else {
            format!(", images {} → {}", self.from_images, self.to_images)
        };
        format!(
            "revision {} → {}{images}",
            self.from_revision, self.to_revision
        )
    }
}

fn revision(v: &Value) -> Option<u64> {
    v.pointer("/metadata/annotations")
        .and_then(|a| a.get(REVISION))
        .and_then(Value::as_str)
        .and_then(|r| r.parse().ok())
}

fn template_images(template: &Value) -> String {
    template
        .pointer("/spec/containers")
        .and_then(Value::as_array)
        .map(|cs| {
            cs.iter()
                .filter_map(|c| c.get("image").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default()
}

/// Works out the revision `rollout.undo` goes back to: `to` if given,
/// else the one before the current.
pub async fn undo_plan(
    conn: &Conn,
    namespace: &str,
    name: &str,
    to: Option<u64>,
) -> Result<UndoPlan, ActionError> {
    let deployments =
        kinds::builtin("Deployment").ok_or_else(|| ActionError::internal("no Deployment kind"))?;
    let replica_sets =
        kinds::builtin("ReplicaSet").ok_or_else(|| ActionError::internal("no ReplicaSet kind"))?;
    let deploy = conn
        .api(&deployments, Some(namespace))
        .get(name)
        .await
        .map_err(kube_error)?;
    let deploy = serde_json::to_value(&deploy).unwrap_or(Value::Null);
    let uid = deploy
        .pointer("/metadata/uid")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let current = revision(&deploy).unwrap_or(0);
    let selector = deploy
        .pointer("/spec/selector/matchLabels")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    let sets = conn
        .api(&replica_sets, Some(namespace))
        .list(&ListParams::default().labels(&selector))
        .await
        .map_err(kube_error)?;
    let mut owned: Vec<(u64, Value)> = sets
        .items
        .iter()
        .map(|rs| serde_json::to_value(rs).unwrap_or(Value::Null))
        .filter(|rs| {
            rs.pointer("/metadata/ownerReferences")
                .and_then(Value::as_array)
                .is_some_and(|refs| {
                    refs.iter()
                        .any(|r| r.get("uid").and_then(Value::as_str) == Some(uid))
                })
        })
        .filter_map(|rs| revision(&rs).map(|r| (r, rs)))
        .collect();
    owned.sort_by_key(|(r, _)| *r);
    let pick = match to {
        Some(want) => owned.iter().find(|(r, _)| *r == want),
        None => owned.iter().rev().find(|(r, _)| *r < current),
    };
    let Some((to_revision, rs)) = pick else {
        return Err(match to {
            Some(want) => {
                ActionError::not_found(format!("deployment {name} has no revision {want}"))
            }
            None => ActionError::failed(format!(
                "deployment {name} has no previous revision to roll back to"
            )),
        });
    };
    let mut template = rs.pointer("/spec/template").cloned().unwrap_or(Value::Null);
    if let Some(labels) = template
        .pointer_mut("/metadata/labels")
        .and_then(Value::as_object_mut)
    {
        labels.remove("pod-template-hash");
    }
    let from_template = deploy
        .pointer("/spec/template")
        .cloned()
        .unwrap_or(Value::Null);
    Ok(UndoPlan {
        from_revision: current,
        to_revision: *to_revision,
        from_images: template_images(&from_template),
        to_images: template_images(&template),
        template,
    })
}

/// Restores `plan`'s pod template (a replace, so a concurrent change is a
/// conflict rather than lost).
pub async fn undo(
    conn: &Conn,
    namespace: &str,
    name: &str,
    plan: &UndoPlan,
) -> Result<(), ActionError> {
    let deployments =
        kinds::builtin("Deployment").ok_or_else(|| ActionError::internal("no Deployment kind"))?;
    let api = conn.api(&deployments, Some(namespace));
    let mut deploy = api.get(name).await.map_err(kube_error)?;
    if let Some(spec) = deploy.data.get_mut("spec").and_then(Value::as_object_mut) {
        spec.insert("template".into(), plan.template.clone());
    } else {
        return Err(ActionError::failed(format!(
            "deployment {name} has no spec"
        )));
    }
    api.replace(name, &PostParams::default(), &deploy)
        .await
        .map_err(kube_error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_conflicts_name_their_fields() {
        let one = takeovers(
            "Apply failed with 1 conflict: conflict with \"kubectl-create\" using v1: .data.feature_x",
        )
        .unwrap();
        assert_eq!(
            one,
            vec![Takeover {
                manager: "kubectl-create".into(),
                fields: vec![".data.feature_x".into()],
            }]
        );
        let many = takeovers(
            "Apply failed with 3 conflicts: conflicts with \"helm\" using apps/v1:\n- .spec.replicas\n- .spec.template.spec.containers[name=\"api\"].image\nconflict with \"kube-controller-manager\" with subresource \"scale\" using apps/v1: .spec.replicas",
        )
        .unwrap();
        assert_eq!(many.len(), 2);
        assert_eq!(many[0].manager, "helm");
        assert_eq!(
            many[0].fields,
            [
                ".spec.replicas",
                ".spec.template.spec.containers[name=\"api\"].image"
            ]
        );
        assert_eq!(many[1].manager, "kube-controller-manager");
        assert_eq!(many[1].fields, [".spec.replicas"]);
        assert!(takeovers("the object has been modified").is_none());
    }

    #[test]
    fn civil_dates_round_trip() {
        for days in [0, 1, 59, 365, 10_957, 20_000] {
            let (y, m, d) = civil_from_days(days);
            let text = format!("{y:04}-{m:02}-{d:02}T00:00:00Z");
            assert_eq!(
                crate::table::parse_rfc3339(&text),
                Some(days * 86_400),
                "{text}"
            );
        }
        assert!(now_rfc3339().ends_with('Z'));
    }
}
