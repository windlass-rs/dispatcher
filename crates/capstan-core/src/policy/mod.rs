//! Capstan's approval policy, as data, on the kernel's rule engine
//! ([`windlass_core::policy::PolicyEngine`] of [`CapstanRule`]s).
//!
//! The user's own `capstan` commands may run anything. For agents (MCP
//! clients, coding agents running `capstan`), rules are checked in this
//! order and the first match decides: the fixed rules ([`FIXED_RULES`]),
//! the user's `policy.toml` (`$CAPSTAN_POLICY_FILE`, else `<config
//! dir>/capstan/policy.toml`), the built-in rules ([`BUILTIN_RULES`]).
//!
//! | rule | what | decision |
//! |---|---|---|
//! | `fixed:approvals` | `approval.*` | deny |
//! | `fixed:policy` | `policy.*` | deny |
//! | `fixed:secrets` | `secret.*` (the kernel's reserved prefix) | deny |
//! | `fixed:reveal` | `resource.reveal` (Secret values) | deny |
//! | `fixed:tag` | `context.tag` (prod tags, protected namespaces) | deny |
//! | `fixed:protected` | any change in a protected namespace (not a dry run) | deny |
//! | `fixed:prod-delete` | `resource.delete` on a prod context | deny |
//! | `fixed:protected-access` | `pod.exec` or `port.forward` in a protected namespace | deny |
//! | `fixed:prod-exec` | `pod.exec` on a prod context | deny |
//! | `builtin:unknown-context` | a context that isn't in the kubeconfig | allow (the action fails) |
//! | `builtin:dry-run` | `resource.apply` with `dry_run` | allow |
//! | `builtin:prod-logs` | `log.read` on a prod context | ask; a session grant covers that context and namespace |
//! | `builtin:reads` | every read (`context.list`, `resource.list`, `resource.get`, `resource.diff`, `event.list`, `log.read`, `port.list`) | allow |
//! | `builtin:prod-changes` | any change on a prod context | ask, every time, with the diff |
//! | `builtin:bulk-delete` | `resource.delete` matching more than one object | ask, every time |
//! | `builtin:exec` | `pod.exec` | ask, every time, with the command |
//! | `builtin:prod-forward` | `port.forward` on a prod context | ask, every time |
//! | `builtin:forward` | `port.forward` | ask; a session grant covers that target in that context and namespace |
//! | `builtin:port-stop` | `port.stop` of forwards the caller started (a local listener) | allow |
//! | `builtin:port-stop-others` | `port.stop` of a forward someone else started (the user, another agent or app) | ask |
//! | `builtin:changes` | `resource.apply`, `resource.delete`, `workload.scale`, `workload.restart`, `rollout.undo` | ask; a session grant covers that context and verb |
//! | `builtin:ask` | anything else | ask |
//!
//! Before the rules run, a resolver works out what an agent's call
//! touches ([`KubeTarget`]): the context (from the kubeconfig, and its
//! tags from `capstan.toml`), the namespaces and whether one is protected,
//! the kinds and the verb. For changes it asks the cluster first: a
//! server-side dry run and its diff for `resource.apply`, the current
//! replica count for `workload.scale`, the matched objects for a
//! `resource.delete` by selector, the revisions for `rollout.undo`. The
//! approval shows that change summary and diff. Handlers get the target
//! back and refuse to run if the context was repointed meanwhile.

mod rule;

use std::path::PathBuf;

use futures::future::BoxFuture;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use windlass_core::action::{
    ActionError, ApprovalTarget, ResolveContext, TargetCheck, TargetResolver,
};
use windlass_core::policy::{Call, EnginePolicy, PolicyEngine, PolicyHooks};
use windlass_core::text::caller_label;

pub use rule::CapstanRule;

use crate::clusters::Clusters;
use crate::config::{ConfigStore, Fingerprint, is_protected};
use crate::ops::{self, Conn};

pub const FIXED_RULES: &str = include_str!("fixed.toml");
pub const BUILTIN_RULES: &str = include_str!("builtin.toml");

/// The key approvals show a [`KubeTarget`] under.
pub const TARGET_KEY: &str = "kube";

/// What a call does, as rules name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Verb {
    Contexts,
    List,
    Get,
    Logs,
    Events,
    Diff,
    Apply,
    Delete,
    Scale,
    Restart,
    Undo,
    Reveal,
    Tag,
    Exec,
    Forward,
    Stop,
}

impl Verb {
    pub const ALL: &[Verb] = &[
        Self::Contexts,
        Self::List,
        Self::Get,
        Self::Logs,
        Self::Events,
        Self::Diff,
        Self::Apply,
        Self::Delete,
        Self::Scale,
        Self::Restart,
        Self::Undo,
        Self::Reveal,
        Self::Tag,
        Self::Exec,
        Self::Forward,
        Self::Stop,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Contexts => "contexts",
            Self::List => "list",
            Self::Get => "get",
            Self::Logs => "logs",
            Self::Events => "events",
            Self::Diff => "diff",
            Self::Apply => "apply",
            Self::Delete => "delete",
            Self::Scale => "scale",
            Self::Restart => "restart",
            Self::Undo => "undo",
            Self::Reveal => "reveal",
            Self::Tag => "tag",
            Self::Exec => "exec",
            Self::Forward => "forward",
            Self::Stop => "stop",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|v| v.as_str().eq_ignore_ascii_case(text))
    }

    /// The verb of an action.
    pub fn of(action: &str) -> Option<Self> {
        Some(match action {
            "context.list" => Self::Contexts,
            "context.tag" => Self::Tag,
            "resource.list" => Self::List,
            "resource.get" => Self::Get,
            "resource.reveal" => Self::Reveal,
            "log.read" => Self::Logs,
            "event.list" => Self::Events,
            "resource.diff" => Self::Diff,
            "resource.apply" => Self::Apply,
            "resource.delete" => Self::Delete,
            "workload.scale" => Self::Scale,
            "workload.restart" => Self::Restart,
            "rollout.undo" => Self::Undo,
            "pod.exec" => Self::Exec,
            "port.forward" => Self::Forward,
            "port.stop" => Self::Stop,
            _ => return None,
        })
    }
}

/// What an agent's call touches, worked out before the rules run. Never
/// holds a credential or a Secret value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KubeTarget {
    pub context: String,
    /// The context is in the kubeconfig.
    pub known: bool,
    /// Its cluster's server host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<String>,
    /// The kubeconfig user it acts as (a name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Where the context pointed when the call was decided on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<Fingerprint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub prod: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prod_reason: Option<String>,
    pub verb: Verb,
    /// Every namespace the call touches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub namespaces: Vec<String>,
    /// One of them is protected.
    pub protected: bool,
    /// Every kind the call touches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    /// The object(s): `deployment/api`, or a selector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<String>,
    /// How many objects a selector matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    /// More than one object through a selector.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bulk: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
    /// The change, one line: `replicas 3 → 0`, `update deployment/api:
    /// +2 −2 lines`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    /// The diff (Secret values masked), shown under the approval prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// `port.stop`: every forward it stops was started by this caller
    /// (true when it stops none).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own: bool,
    /// `resource.apply`: the change that was previewed (and shown with an
    /// approval), [`ops::Preview::changes`]. The handler applies only
    /// that change.
    #[serde(skip)]
    pub previewed: Option<String>,
}

impl KubeTarget {
    fn new(context: &str, verb: Verb) -> Self {
        Self {
            context: context.to_owned(),
            known: false,
            cluster: None,
            user: None,
            fingerprint: None,
            tags: Vec::new(),
            prod: false,
            prod_reason: None,
            verb,
            namespaces: Vec::new(),
            protected: false,
            kinds: Vec::new(),
            object: None,
            count: None,
            bulk: false,
            dry_run: false,
            change: None,
            detail: None,
            own: false,
            previewed: None,
        }
    }

    /// `delete deployment/api in shop`.
    fn phrase(&self) -> String {
        let what = self.object.clone().unwrap_or_else(|| {
            self.kinds
                .first()
                .map(|k| k.to_ascii_lowercase())
                .unwrap_or_default()
        });
        let place = match self.namespaces.as_slice() {
            [] => String::new(),
            [one] => format!(" in namespace {one}"),
            many => format!(" in namespaces {}", many.join(", ")),
        };
        let verb = match self.verb {
            Verb::Logs => "read the logs of",
            Verb::Undo => "roll back",
            Verb::Reveal => "reveal",
            Verb::Exec => "run a command in",
            Verb::Forward => "forward a local port to",
            Verb::Stop => "stop the port forward to",
            Verb::Apply if self.dry_run => "dry-run apply",
            v => v.as_str(),
        };
        format!("{verb} {what}{place}").replace("  ", " ")
    }
}

/// The actions whose calls are resolved (every one that names a context).
pub const RESOLVED: &[&str] = &[
    "context.tag",
    "resource.list",
    "resource.get",
    "resource.reveal",
    "log.read",
    "event.list",
    "resource.diff",
    "resource.apply",
    "resource.delete",
    "workload.scale",
    "workload.restart",
    "rollout.undo",
    "pod.exec",
    "port.forward",
    "port.stop",
];

/// The longest diff an approval carries.
const DETAIL_MAX: usize = 16 * 1024;

/// Works out a [`KubeTarget`].
struct Resolver;

impl TargetResolver for Resolver {
    fn resolve<'a>(
        &'a self,
        cx: &'a ResolveContext<'a>,
        input: &'a Value,
    ) -> BoxFuture<'a, Result<TargetCheck, ActionError>> {
        Box::pin(async move {
            let action = cx.spec().id.as_str().to_owned();
            if action == "port.stop" {
                let forwards = cx.service::<crate::forward::Forwards>()?;
                return Ok(TargetCheck::Resolved(ApprovalTarget::new(
                    TARGET_KEY,
                    resolve_stop(&forwards, cx.caller(), input),
                )));
            }
            let clusters = cx.service::<Clusters>()?;
            let config = cx.service::<ConfigStore>()?;
            let target = resolve(&clusters, &config, &action, input).await?;
            Ok(TargetCheck::Resolved(ApprovalTarget::new(
                TARGET_KEY, target,
            )))
        })
    }
}

/// What a `port.stop` call would stop: the forward(s), and whether `caller`
/// started every one of them ([`KubeTarget::own`]). Stopping closes a
/// listener on this computer and changes nothing in a cluster, so the
/// target is neither prod nor protected; the context is the forward's
/// (several: the first's, the rest named in `object`).
pub fn resolve_stop(
    forwards: &crate::forward::Forwards,
    caller: &windlass_core::action::Caller,
    input: &Value,
) -> KubeTarget {
    let all = input.get("all").and_then(Value::as_bool).unwrap_or(false);
    let stopping = forwards.owned(text(input, "id"), all);
    let context = stopping
        .first()
        .map(|(f, _)| f.context.clone())
        .unwrap_or_default();
    let mut target = KubeTarget::new(&context, Verb::Stop);
    // Nothing to look up in a kubeconfig: a listener on this computer.
    target.known = true;
    target.own = stopping
        .iter()
        .all(|(_, owner)| owner.as_ref() == Some(caller));
    let mut namespaces: Vec<String> = stopping.iter().map(|(f, _)| f.namespace.clone()).collect();
    namespaces.sort();
    namespaces.dedup();
    target.object = Some(match stopping.as_slice() {
        [] => "no running forward".to_owned(),
        [(one, _)] => format!(
            "{} ({}, started by {})",
            one.target, one.address, one.started_by
        ),
        many => format!("{} forwards", many.len()),
    });
    if let [ns] = namespaces.as_slice() {
        target.namespaces = vec![ns.clone()];
    }
    target
}

fn text<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// What `action` with `input` would touch, reading the kubeconfig and
/// `capstan.toml`, and (for changes) previewing it on the cluster.
pub async fn resolve(
    clusters: &Clusters,
    config: &ConfigStore,
    action: &str,
    input: &Value,
) -> Result<KubeTarget, ActionError> {
    let verb =
        Verb::of(action).ok_or_else(|| ActionError::internal(format!("{action} has no verb")))?;
    let context = text(input, "context").unwrap_or_default();
    let mut target = KubeTarget::new(context, verb);
    let Ok(info) = clusters.context(context) else {
        return Ok(target);
    };
    target.known = true;
    target.cluster = Some(info.host().to_owned());
    target.user = Some(info.user.clone());
    let fingerprint = info.fingerprint();
    // A file that can't be read: every context is prod until it's fixed.
    let (tagging, protected_list) = match config.load() {
        Ok(file) => {
            let t = file.tagging(&info.name, &fingerprint);
            let p = t.protected_namespaces.clone();
            (t, p)
        }
        Err(e) => {
            let mut t = crate::config::ConfigFile::default().tagging(&info.name, &fingerprint);
            t.prod = true;
            t.prod_reason = Some(format!("{e}: treated as prod until it is fixed"));
            let p = t.protected_namespaces.clone();
            (t, p)
        }
    };
    target.fingerprint = Some(fingerprint);
    target.tags = tagging.tags;
    target.prod = tagging.prod;
    target.prod_reason = tagging.prod_reason;
    target.dry_run = input
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let namespace = text(input, "namespace")
        .unwrap_or_else(|| info.default_namespace())
        .to_owned();
    let all_namespaces = input
        .get("all_namespaces")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    match verb {
        Verb::Contexts | Verb::Tag => {}
        Verb::Apply | Verb::Diff => {
            let docs = text(input, "manifest")
                .map(crate::manifest::parse)
                .transpose()
                .map_err(|e| {
                    ActionError::invalid_input(format!("the manifest doesn't parse: {e}"))
                })?
                .unwrap_or_default();
            // What the objects say, without the cluster.
            for doc in &docs {
                if let Some(kind) = doc.get("kind").and_then(Value::as_str) {
                    target.kinds.push(kind.to_owned());
                    let name = doc
                        .pointer("/metadata/name")
                        .and_then(Value::as_str)
                        .unwrap_or("?");
                    let ns = doc
                        .pointer("/metadata/namespace")
                        .and_then(Value::as_str)
                        .map_or_else(|| namespace.clone(), str::to_owned);
                    let cluster_scoped = crate::kinds::builtin_gvk(
                        doc.get("apiVersion").and_then(Value::as_str).unwrap_or(""),
                        kind,
                    )
                    .is_some_and(|k| !k.namespaced);
                    if kind == "Namespace" {
                        target.namespaces.push(name.to_owned());
                    } else if !cluster_scoped {
                        target.namespaces.push(ns);
                    }
                }
            }
            target.kinds.sort();
            target.kinds.dedup();
            target.namespaces.sort();
            target.namespaces.dedup();
            target.object = Some(match docs.len() {
                1 => format!(
                    "{}/{}",
                    target
                        .kinds
                        .first()
                        .map(|k| k.to_ascii_lowercase())
                        .unwrap_or_default(),
                    docs[0]
                        .pointer("/metadata/name")
                        .and_then(Value::as_str)
                        .unwrap_or("?")
                ),
                n => format!("{n} objects"),
            });
            // The preview an approval shows. Not for reads or dry runs,
            // which are allowed.
            if verb == Verb::Apply && !target.dry_run {
                match preview_apply(clusters, &info.name, docs, &namespace).await {
                    Ok(preview) => {
                        target.change = Some(preview.summary());
                        target.detail = Some(cut(&preview.diff.text, DETAIL_MAX));
                        target.previewed = Some(preview.changes());
                    }
                    Err(e) => target.change = Some(format!("no preview: {}", e.message)),
                }
            }
        }
        _ => {
            let name = text(input, "name");
            // `deployment/api`, `svc/api`: a kind and a name.
            let named = name
                .filter(|_| matches!(verb, Verb::Logs | Verb::Exec | Verb::Forward))
                .and_then(|n| n.split_once('/'));
            let kind_name = match verb {
                Verb::Logs | Verb::Exec | Verb::Forward => Some(
                    named
                        .and_then(|(k, _)| crate::kinds::builtin(k))
                        .map_or_else(|| "Pod".to_owned(), |k| k.kind().to_owned()),
                ),
                Verb::Events => Some("Event".to_owned()),
                Verb::Reveal => Some("Secret".to_owned()),
                Verb::Undo => Some("Deployment".to_owned()),
                _ => text(input, "kind").map(str::to_owned),
            };
            let builtin = kind_name.as_deref().and_then(crate::kinds::builtin);
            let kind = builtin
                .as_ref()
                .map(|k| k.kind().to_owned())
                .or(kind_name.clone());
            let cluster_scoped = builtin.as_ref().is_some_and(|k| !k.namespaced);
            if let Some(kind) = &kind {
                target.kinds.push(kind.clone());
            }
            if kind.as_deref() == Some("Namespace") {
                target.namespaces.extend(name.map(str::to_owned));
            } else if !cluster_scoped && !all_namespaces {
                target.namespaces.push(namespace.clone());
            }
            let kind_lower = kind.clone().unwrap_or_default().to_ascii_lowercase();
            target.object = match (name, text(input, "selector")) {
                (Some(_), _) if named.is_some() => Some(format!(
                    "{kind_lower}/{}",
                    named.map(|(_, n)| n).unwrap_or_default()
                )),
                (Some(name), _) => Some(format!("{kind_lower}/{name}")),
                (None, Some(selector)) => Some(format!("{kind_lower} matching {selector}")),
                (None, None) => None,
            };
            if verb == Verb::Exec {
                target.change = Some(exec_change(input));
            }
            if verb == Verb::Forward {
                target.change = Some(forward_change(input));
            }
            if matches!(
                verb,
                Verb::Delete | Verb::Scale | Verb::Restart | Verb::Undo
            ) {
                change_preview(clusters, &info.name, verb, input, &namespace, &mut target).await;
            }
        }
    }
    target.protected = target
        .namespaces
        .iter()
        .any(|ns| is_protected(&protected_list, ns));
    Ok(target)
}

/// `` `ls -la /app` in container api `` (credential-looking arguments
/// masked).
fn exec_change(input: &Value) -> String {
    let args: Vec<String> = input
        .get("command")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let line = crate::mask::command_line(&crate::mask::redact_command(&args));
    let line = crate::text::one_line(&line, 300);
    let container = text(input, "container")
        .map(|c| format!(" in container {c}"))
        .unwrap_or_default();
    let stdin = input
        .get("stdin")
        .and_then(Value::as_str)
        .map(|s| format!(", with {} bytes of stdin", s.len()))
        .unwrap_or_default();
    format!("`{line}`{container}{stdin}")
}

/// `127.0.0.1:8080 → port 80`.
fn forward_change(input: &Value) -> String {
    let local = input
        .get("local_port")
        .and_then(Value::as_u64)
        .filter(|p| *p != 0)
        .map_or_else(
            || "127.0.0.1 (any port)".to_owned(),
            |p| format!("127.0.0.1:{p}"),
        );
    let port = input
        .get("port")
        .and_then(Value::as_u64)
        .map_or_else(|| "its first port".to_owned(), |p| format!("port {p}"));
    format!("{local} → {port}")
}

async fn preview_apply(
    clusters: &Clusters,
    context: &str,
    docs: Vec<Value>,
    namespace: &str,
) -> Result<ops::Preview, ActionError> {
    let conn = Conn::open(clusters, context).await?;
    let planned = ops::place(&conn, docs, namespace).await?;
    ops::apply(&conn, &planned, false, None).await
}

/// The change summary of a delete, scale, restart or undo, from the
/// cluster. A failure is said in the summary: the rules still decide on
/// the rest, and the action reports it.
async fn change_preview(
    clusters: &Clusters,
    context: &str,
    verb: Verb,
    input: &Value,
    namespace: &str,
    target: &mut KubeTarget,
) {
    let result: Result<String, ActionError> = async {
        let conn = Conn::open(clusters, context).await?;
        let name = text(input, "name").unwrap_or_default();
        match verb {
            Verb::Delete => {
                let kind = conn.kind(text(input, "kind").unwrap_or_default()).await?;
                let ns = kind.namespaced.then_some(namespace);
                match text(input, "selector") {
                    Some(selector) if text(input, "name").is_none() => {
                        let names = ops::matching(&conn, &kind, ns, selector).await?;
                        target.count = Some(names.len());
                        target.bulk = names.len() > 1;
                        let listed = names
                            .iter()
                            .take(10)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ");
                        Ok(format!(
                            "{} {} ({listed})",
                            names.len(),
                            if names.len() == 1 {
                                "object"
                            } else {
                                "objects"
                            }
                        ))
                    }
                    _ => {
                        target.count = Some(1);
                        Ok(format!(
                            "delete {}/{name}",
                            kind.kind().to_ascii_lowercase()
                        ))
                    }
                }
            }
            Verb::Scale => {
                let kind = ops::workload_kind(
                    &conn,
                    text(input, "kind").unwrap_or_default(),
                    ops::SCALABLE,
                )
                .await?;
                let from = ops::replicas(&conn, &kind, namespace, name).await?;
                let to = input.get("replicas").and_then(Value::as_i64).unwrap_or(0);
                Ok(format!("replicas {from} → {to}"))
            }
            Verb::Restart => Ok("rollout restart: new pods replace the old ones".to_owned()),
            Verb::Undo => {
                let to = input.get("to_revision").and_then(Value::as_u64);
                Ok(ops::undo_plan(&conn, namespace, name, to).await?.summary())
            }
            _ => Ok(String::new()),
        }
    }
    .await;
    target.change = Some(match result {
        Ok(text) => text,
        Err(e) => format!("no preview: {}", e.message),
    });
}

/// `text`, at most `max` bytes (cut at a line).
fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let head = &text[..end];
    let head = head.rfind('\n').map_or(head, |at| &head[..at + 1]);
    format!("{head}… (diff cut at {max} bytes)\n")
}

pub type CapstanEngine = PolicyEngine<CapstanRule>;
pub type CapstanPolicy = EnginePolicy<CapstanRule>;

/// The engine with Capstan's fixed and built-in rules.
pub fn engine() -> CapstanEngine {
    PolicyEngine::from_rule_files(FIXED_RULES, BUILTIN_RULES)
}

/// The approval policy: the engine (plus the user's `policy.toml`, re-read
/// when it changes), the resolver and Capstan's words.
pub fn policy(user_file: Option<PathBuf>) -> CapstanPolicy {
    let engine = match user_file {
        Some(path) => engine().with_file(path),
        None => engine(),
    };
    EnginePolicy::new(engine)
        .hooks(Words)
        .resolve(RESOLVED, Resolver)
}

/// Capstan's prompts, reasons and grant keys.
#[derive(Debug, Clone, Copy)]
pub struct Words;

impl PolicyHooks<CapstanRule> for Words {
    /// `Claude Code wants to scale deployment/api in namespace shop on
    /// kind-prod (PROD, 127.0.0.1:6443): replicas 3 → 0`.
    fn prompt(&self, call: &Call<'_, KubeTarget>) -> String {
        let who = caller_label(call.caller);
        let Some(t) = call.target else {
            return format!("{who} wants to run {} ({})", call.spec.id, call.spec.title);
        };
        let mut place = Vec::new();
        if t.prod {
            place.push("PROD".to_owned());
        }
        if let Some(host) = &t.cluster {
            place.push(host.clone());
        }
        let place = if place.is_empty() {
            String::new()
        } else {
            format!(" ({})", place.join(", "))
        };
        let change = t
            .change
            .as_deref()
            .map(|c| format!(": {c}"))
            .unwrap_or_default();
        format!(
            "{who} wants to {} on {}{place}{change}",
            t.phrase(),
            t.context
        )
    }

    fn reason(&self, call: &Call<'_, KubeTarget>) -> String {
        let t = call.target;
        let prod_why = t
            .and_then(|t| t.prod_reason.as_deref())
            .map(|r| format!(" ({r})"))
            .unwrap_or_default();
        let ctx = t.map(|t| t.context.as_str()).unwrap_or("?");
        match call.evaluation.rule.as_str() {
            "builtin:prod-changes" => {
                format!("context {ctx} is prod{prod_why}: every change asks, every time")
            }
            "builtin:prod-logs" => {
                format!("context {ctx} is prod{prod_why}: its logs can hold secrets")
            }
            "fixed:prod-delete" => format!(
                "context {ctx} is prod{prod_why}: agents never delete there; the user can run \
                 `capstan delete` themselves"
            ),
            "fixed:prod-exec" => format!(
                "context {ctx} is prod{prod_why}: agents never run commands in its pods; the user \
                 can run `capstan exec` themselves"
            ),
            "builtin:exec" => {
                "a command in a container can do anything the container can: it asks every time"
                    .to_owned()
            }
            "builtin:prod-forward" => {
                format!("context {ctx} is prod{prod_why}: every forward asks, every time")
            }
            "fixed:protected-access" => {
                let protected = t.map(|t| t.namespaces.join(", ")).unwrap_or_default();
                format!(
                    "namespace {protected} is protected on {ctx}: agents never run commands in \
                     its pods or forward ports to them"
                )
            }
            "fixed:protected" => {
                let protected = t.map(|t| t.namespaces.join(", ")).unwrap_or_default();
                format!(
                    "namespace {protected} is protected on {ctx}: agents never change anything \
                     there"
                )
            }
            _ => call.evaluation.reason.clone(),
        }
    }

    /// Logs: the same context and namespace. Forwards: the same target.
    /// Stopping someone else's forward: that forward. Changes: the same
    /// context and verb.
    fn grant_key(&self, call: &Call<'_, KubeTarget>) -> Option<String> {
        let t = call.target?;
        match t.verb {
            Verb::Forward => Some(format!(
                "{}/{}:forward:{}",
                t.context,
                t.namespaces.first().map_or("", String::as_str),
                t.object.as_deref().unwrap_or_default()
            )),
            // Someone else's forward: that forward only.
            Verb::Stop => Some(format!(
                "{}:stop:{}",
                t.context,
                t.object.as_deref().unwrap_or_default()
            )),
            Verb::Logs => Some(format!(
                "{}/{}:logs",
                t.context,
                t.namespaces.first().map_or("", String::as_str)
            )),
            v => Some(format!("{}:{}", t.context, v.as_str())),
        }
    }
}

/// The check every handler makes for an agent's call: the context still
/// points where it did when the call was decided on (and exists, if it
/// didn't then).
pub fn check_approved(
    cx: &windlass_core::action::ActionContext,
    info: &crate::clusters::ContextInfo,
) -> Result<(), ActionError> {
    if cx.caller().acts_for_user() {
        return Ok(());
    }
    match cx.approved_target::<KubeTarget>() {
        Some(t) if !t.known => Err(ActionError::conflict(format!(
            "context {} appeared while the call was being decided on; try again",
            info.name
        ))),
        Some(t) if t.fingerprint.as_ref() != Some(&info.fingerprint()) => {
            Err(ActionError::conflict(format!(
                "context {} now points at {} (as {}): not where it pointed when the call was \
                 decided on; try again",
                info.name, info.server, info.user
            )))
        }
        Some(_) => Ok(()),
        // Agents' calls of resolved actions always have a target.
        None => Err(ActionError::conflict(
            "this call wasn't decided on its context; try again",
        )),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use windlass_core::policy::{PolicyFile, RuleSource};

    use super::*;

    #[test]
    fn the_rule_files_parse() {
        let ids = |text, source| {
            PolicyFile::<CapstanRule>::parse(text, source)
                .unwrap()
                .rules
                .iter()
                .map(|r| r.reference())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(FIXED_RULES, RuleSource::Fixed),
            [
                "fixed:approvals",
                "fixed:policy",
                "fixed:secrets",
                "fixed:reveal",
                "fixed:tag",
                "fixed:protected",
                "fixed:prod-delete",
                "fixed:protected-access",
                "fixed:prod-exec"
            ]
        );
        assert_eq!(
            ids(BUILTIN_RULES, RuleSource::Builtin),
            [
                "builtin:unknown-context",
                "builtin:dry-run",
                "builtin:prod-logs",
                "builtin:reads",
                "builtin:prod-changes",
                "builtin:bulk-delete",
                "builtin:exec",
                "builtin:prod-forward",
                "builtin:forward",
                "builtin:port-stop",
                "builtin:port-stop-others",
                "builtin:changes",
                "builtin:ask"
            ]
        );
    }

    #[test]
    fn bad_conditions_are_refused() {
        for bad in [
            "[[rule]]\nverb = \"explode\"\ndecision = \"ask\"",
            "[[rule]]\ntags = []\ndecision = \"ask\"",
            "[[rule]]\nhost = \"x\"\ndecision = \"ask\"",
        ] {
            assert!(engine().with_toml(bad).is_err(), "{bad}");
        }
        assert!(
            engine()
                .with_toml("[[rule]]\nverb = [\"delete\", \"scale\"]\nnamespace = \"pay*\"\ndecision = \"deny\"")
                .is_ok()
        );
    }
}
