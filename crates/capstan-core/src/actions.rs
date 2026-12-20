//! Capstan's actions: everything it can do, for people, the CLI, coding
//! agents and MCP clients alike. Every call names its context: there is
//! no implicit current context (the CLI fills in the kubeconfig's for the
//! user, and says so).

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use futures::future::{BoxFuture, FutureExt};
use kube::api::{ListParams, LogParams};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use windlass_core::action::{Action, ActionContext, ActionError, RegistryError, SideEffect};

use crate::clusters::Clusters;
use crate::config::ConfigStore;
use crate::ops::{self, Conn, ObjectChange, kube_error};
use crate::policy::{KubeTarget, check_approved};
use crate::{Capstan, table};

pub fn register(
    builder: &mut windlass_core::action::RegistryBuilder<Capstan>,
) -> Result<(), RegistryError> {
    builder
        .register(ContextList)?
        .register(ContextTag)?
        .register(ResourceList)?
        .register(ResourceGet)?
        .register(ResourceReveal)?
        .register(LogRead)?
        .register(EventList)?
        .register(ResourceDiff)?
        .register(ResourceApply)?
        .register(ResourceDelete)?
        .register(WorkloadScale)?
        .register(WorkloadRestart)?
        .register(RolloutUndo)?;
    crate::pod_actions::register(builder)
}

macro_rules! run {
    ($body:expr) => {
        async move { $body }.boxed()
    };
}

/// The context of a call, checked against what an agent's call was
/// decided on.
pub(crate) async fn open(cx: &ActionContext, context: &str) -> Result<Conn, ActionError> {
    let clusters = cx.service::<Clusters>()?;
    let conn = Conn::open(&clusters, context).await?;
    check_approved(cx, &conn.info)?;
    Ok(conn)
}

/// Refuses anyone but the user's own clients (on top of the fixed rules).
fn user_only(cx: &ActionContext, what: &str) -> Result<(), ActionError> {
    if cx.caller().acts_for_user() {
        Ok(())
    } else {
        Err(ActionError::denied(format!("{what} is for the user only")))
    }
}

/// Where every call but `context.list` happens.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct On {
    /// The kubeconfig context (`capstan contexts` lists them). Always
    /// named: there is no default context.
    pub context: String,
    /// The namespace. Default: the context's, else `default`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

impl On {
    pub(crate) fn namespace<'a>(&'a self, conn: &'a Conn) -> &'a str {
        self.namespace
            .as_deref()
            .unwrap_or_else(|| conn.info.default_namespace())
    }
}

// ---------------------------------------------------------------- contexts

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct ContextListInput {
    /// Also ask each cluster for its version (5 s timeout each), to tell
    /// which ones answer.
    #[serde(default)]
    pub check: bool,
}

/// One context, with Capstan's view of it.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ContextRow {
    pub name: String,
    pub cluster: String,
    pub server: String,
    /// The kubeconfig user it acts as (a name, never a credential).
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    pub current: bool,
    pub tags: Vec<String>,
    /// Prod contexts: every change asks the user, every time, and agents
    /// can't delete there.
    pub prod: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prod_reason: Option<String>,
    /// capstan.toml's tags were written for another server or user: they
    /// don't apply (a stale `prod` still does).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    /// Agents never change anything in these.
    pub protected_namespaces: Vec<String>,
    /// With `check`: whether the cluster answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reachable: Option<bool>,
    /// With `check`: the server's version, or why it didn't answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ContextListOutput {
    /// The kubeconfig files read.
    pub kubeconfig: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    pub contexts: Vec<ContextRow>,
    /// capstan.toml, where tags and protected namespaces live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<String>,
    /// Why capstan.toml can't be used (every context is then prod).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_error: Option<String>,
}

pub(crate) fn context_row(
    info: &crate::clusters::ContextInfo,
    file: &Result<crate::config::ConfigFile, String>,
) -> ContextRow {
    let fingerprint = info.fingerprint();
    let tagging = match file {
        Ok(file) => file.tagging(&info.name, &fingerprint),
        Err(e) => {
            let mut t = crate::config::ConfigFile::default().tagging(&info.name, &fingerprint);
            t.prod = true;
            t.prod_reason = Some(format!("capstan.toml can't be used ({e})"));
            t
        }
    };
    ContextRow {
        name: info.name.clone(),
        cluster: info.cluster.clone(),
        server: info.server.clone(),
        user: info.user.clone(),
        namespace: info.namespace.clone(),
        current: info.current,
        tags: tagging.tags,
        prod: tagging.prod,
        prod_reason: tagging.prod_reason,
        stale: tagging.stale,
        protected_namespaces: tagging.protected_namespaces,
        reachable: None,
        version: None,
    }
}

#[derive(Debug)]
pub struct ContextList;

impl Action for ContextList {
    const ID: &'static str = "context.list";
    const TITLE: &'static str = "List Contexts";
    const DESCRIPTION: &'static str = "Lists the kubeconfig's contexts with Capstan's view of \
        each: its tags, whether it is prod (changes ask every time; agents can't delete), its \
        protected namespaces, server and user. Every other call names one of these contexts.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = ContextListInput;
    type Output = ContextListOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: ContextListInput,
    ) -> BoxFuture<'static, Result<ContextListOutput, ActionError>> {
        run!({
            let clusters = cx.service::<Clusters>()?;
            let store = cx.service::<ConfigStore>()?;
            let all = clusters.contexts().map_err(ops::cluster_error)?;
            let file = store.load().map_err(|e| e.to_string());
            let mut rows: Vec<ContextRow> =
                all.contexts.iter().map(|c| context_row(c, &file)).collect();
            if input.check {
                let probes = rows.iter().map(|row| {
                    let clusters = std::sync::Arc::clone(&clusters);
                    let name = row.name.clone();
                    async move {
                        let probe = async {
                            let client = clusters.client(&name).await.map_err(|e| e.to_string())?;
                            client
                                .apiserver_version()
                                .await
                                .map(|v| v.git_version)
                                .map_err(|e| e.to_string())
                        };
                        match tokio::time::timeout(Duration::from_secs(5), probe).await {
                            Ok(r) => r,
                            Err(_) => Err("no answer within 5 s".to_owned()),
                        }
                    }
                });
                let results = futures::future::join_all(probes).await;
                for (row, result) in rows.iter_mut().zip(results) {
                    row.reachable = Some(result.is_ok());
                    row.version = Some(result.unwrap_or_else(|e| e));
                }
            }
            Ok(ContextListOutput {
                kubeconfig: clusters
                    .sources()
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect(),
                current: all.current,
                contexts: rows,
                config: store.path().map(|p| p.display().to_string()),
                config_error: file.err(),
            })
        })
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ContextTagInput {
    pub context: String,
    /// The context's tags, replacing the old ones. `prod` (or
    /// `production`) makes it prod; `[]` on a context whose name says prod
    /// marks it as not prod.
    pub tags: Vec<String>,
    /// More namespaces agents may never change on this context, replacing
    /// the old list. Default: unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_namespaces: Option<Vec<String>>,
}

#[derive(Debug)]
pub struct ContextTag;

impl Action for ContextTag {
    const ID: &'static str = "context.tag";
    const TITLE: &'static str = "Tag Context";
    const DESCRIPTION: &'static str = "Sets a context's tags (and protected namespaces) in \
        capstan.toml, bound to where the context points now. For the user only: tags decide \
        what is prod.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = ContextTagInput;
    type Output = ContextRow;

    fn run(
        &self,
        cx: ActionContext,
        input: ContextTagInput,
    ) -> BoxFuture<'static, Result<ContextRow, ActionError>> {
        run!({
            user_only(&cx, "tagging a context")?;
            let clusters = cx.service::<Clusters>()?;
            let store = cx.service::<ConfigStore>()?;
            let info = clusters
                .context(&input.context)
                .map_err(ops::cluster_error)?;
            let tags: Vec<String> = input
                .tags
                .iter()
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
                .collect();
            store
                .set_context(
                    &info.name,
                    &info.fingerprint(),
                    &tags,
                    input.protected_namespaces.as_deref(),
                )
                .map_err(|e| ActionError::failed(e.to_string()))?;
            let file = store.load().map_err(|e| e.to_string());
            Ok(context_row(&info, &file))
        })
    }
}

// --------------------------------------------------------------- resources

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ListInput {
    #[serde(flatten)]
    pub on: On,
    /// A kind, plural or short name: `pods`, `deploy`, `Service`,
    /// `certificates.cert-manager.io`.
    pub kind: String,
    /// Every namespace instead of one.
    #[serde(default)]
    pub all_namespaces: bool,
    /// A label selector: `app=api,tier!=db`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    /// A field selector: `status.phase=Running`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_selector: Option<String>,
    /// At most this many rows (default 200, at most 2000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// Rows of short columns.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct TableOutput {
    pub context: String,
    pub kind: String,
    /// The namespace listed (absent: every namespace, or a cluster-scoped
    /// kind).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    /// There were more than `limit`.
    pub truncated: bool,
}

#[derive(Debug)]
pub struct ResourceList;

impl Action for ResourceList {
    const ID: &'static str = "resource.list";
    const TITLE: &'static str = "List Resources";
    const DESCRIPTION: &'static str = "Lists objects of any kind (pods, deployments, services, \
        CRDs...) in a namespace or all of them, with a label or field selector, as a compact \
        table (name, status, age and the kind's key columns), never full YAML.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = ListInput;
    type Output = TableOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: ListInput,
    ) -> BoxFuture<'static, Result<TableOutput, ActionError>> {
        run!({
            let conn = open(&cx, &input.on.context).await?;
            let kind = conn.kind(&input.kind).await?;
            let ns = (kind.namespaced && !input.all_namespaces)
                .then(|| input.on.namespace(&conn).to_owned());
            let limit = input.limit.unwrap_or(200).clamp(1, 2000);
            let mut params = ListParams::default().limit(limit);
            if let Some(s) = &input.selector {
                params = params.labels(s);
            }
            if let Some(s) = &input.field_selector {
                params = params.fields(s);
            }
            let list = conn
                .api(&kind, ns.as_deref())
                .list(&params)
                .await
                .map_err(kube_error)?;
            let truncated = list
                .metadata
                .continue_
                .as_deref()
                .is_some_and(|c| !c.is_empty())
                || list.items.len() > limit as usize;
            let wide = kind.namespaced && ns.is_none();
            let now = SystemTime::now();
            let mut columns: Vec<String> = Vec::new();
            if wide {
                columns.push("NAMESPACE".into());
            }
            columns.push("NAME".into());
            columns.extend(table::columns(kind.kind()).iter().map(|c| (*c).to_owned()));
            let rows = list
                .items
                .iter()
                .take(limit as usize)
                .map(|o| {
                    let v = ops::shown(o);
                    let mut row = Vec::new();
                    if wide {
                        row.push(o.metadata.namespace.clone().unwrap_or_default());
                    }
                    row.push(o.metadata.name.clone().unwrap_or_default());
                    row.extend(table::row(kind.kind(), &v, now));
                    row
                })
                .collect();
            Ok(TableOutput {
                context: conn.info.name.clone(),
                kind: kind.kind().to_owned(),
                namespace: ns,
                columns,
                rows,
                truncated,
            })
        })
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    #[default]
    Yaml,
    Json,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct GetInput {
    #[serde(flatten)]
    pub on: On,
    /// A kind, plural or short name.
    pub kind: String,
    pub name: String,
    /// `yaml` (default) or `json`.
    #[serde(default)]
    pub format: Format,
    /// Also the object's events.
    #[serde(default)]
    pub events: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct GetOutput {
    pub context: String,
    pub kind: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// The object as YAML (`format: yaml`), managedFields dropped, Secret
    /// values masked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yaml: Option<String>,
    /// The object as JSON (`format: json`), likewise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<Value>,
    /// With `events`: the object's events, oldest first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<TableOutput>,
}

#[derive(Debug)]
pub struct ResourceGet;

impl Action for ResourceGet {
    const ID: &'static str = "resource.get";
    const TITLE: &'static str = "Get Resource";
    const DESCRIPTION: &'static str = "Returns one object as YAML or JSON (managedFields \
        dropped, Secret values always masked as ••••); `events: true` adds its events. \
        Credential-looking env values are masked too, for every caller.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = GetInput;
    type Output = GetOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: GetInput,
    ) -> BoxFuture<'static, Result<GetOutput, ActionError>> {
        run!({
            let conn = open(&cx, &input.on.context).await?;
            let kind = conn.kind(&input.kind).await?;
            let ns = kind
                .namespaced
                .then(|| input.on.namespace(&conn).to_owned());
            let object = conn
                .api(&kind, ns.as_deref())
                .get(&input.name)
                .await
                .map_err(kube_error)?;
            let shown = ops::shown(&object);
            let (yaml, object) = match input.format {
                Format::Yaml => (
                    Some(crate::manifest::yaml(&shown).map_err(ActionError::internal)?),
                    None,
                ),
                Format::Json => (None, Some(shown)),
            };
            let events = if input.events {
                Some(events(&conn, ns.as_deref(), Some((kind.kind(), &input.name)), 100).await?)
            } else {
                None
            };
            Ok(GetOutput {
                context: conn.info.name.clone(),
                kind: kind.kind().to_owned(),
                name: input.name,
                namespace: ns,
                yaml,
                object,
                events,
            })
        })
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct RevealInput {
    #[serde(flatten)]
    pub on: On,
    /// The Secret's name.
    pub name: String,
    /// Only this key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct RevealOutput {
    pub context: String,
    pub namespace: String,
    pub name: String,
    /// Each key's value, decoded (UTF-8 values as text).
    pub data: BTreeMap<String, String>,
    /// Keys whose values aren't UTF-8: shown as base64.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub binary: Vec<String>,
}

#[derive(Debug)]
pub struct ResourceReveal;

impl Action for ResourceReveal {
    const ID: &'static str = "resource.reveal";
    const TITLE: &'static str = "Reveal Secret";
    const DESCRIPTION: &'static str = "Shows a Secret's values. For the user only: agents and \
        MCP clients are always denied.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = RevealInput;
    type Output = RevealOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: RevealInput,
    ) -> BoxFuture<'static, Result<RevealOutput, ActionError>> {
        run!({
            user_only(&cx, "revealing a Secret's values")?;
            let conn = open(&cx, &input.on.context).await?;
            let kind = crate::kinds::builtin("Secret")
                .ok_or_else(|| ActionError::internal("no Secret kind"))?;
            let ns = input.on.namespace(&conn).to_owned();
            let secret = conn
                .api(&kind, Some(&ns))
                .get(&input.name)
                .await
                .map_err(kube_error)?;
            let mut data = BTreeMap::new();
            let mut binary = Vec::new();
            if let Some(map) = secret.data.get("data").and_then(Value::as_object) {
                for (key, value) in map {
                    if input.key.as_ref().is_some_and(|k| k != key) {
                        continue;
                    }
                    let encoded = value.as_str().unwrap_or_default();
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(encoded)
                        .unwrap_or_default();
                    match String::from_utf8(bytes) {
                        Ok(text) => {
                            data.insert(key.clone(), text);
                        }
                        Err(_) => {
                            data.insert(key.clone(), encoded.to_owned());
                            binary.push(key.clone());
                        }
                    }
                }
            }
            if let Some(key) = &input.key
                && data.is_empty()
            {
                return Err(ActionError::not_found(format!(
                    "secret {} has no key {key:?}",
                    input.name
                )));
            }
            Ok(RevealOutput {
                context: conn.info.name.clone(),
                namespace: ns,
                name: input.name,
                data,
                binary,
            })
        })
    }
}

// -------------------------------------------------------------------- logs

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct LogInput {
    #[serde(flatten)]
    pub on: On,
    /// A pod, or a workload's pods: `deployment/api`, `statefulset/db`,
    /// `daemonset/agent`, `job/migrate` (up to 10 pods).
    pub name: String,
    /// The container (default: the pod's only or default one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    /// The last lines of each pod (default 200, at most 5000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail: Option<u32>,
    /// Only lines newer than this: `30s`, `10m`, `2h`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// The previous (crashed) container's logs.
    #[serde(default)]
    pub previous: bool,
    /// Only lines containing this text (case-insensitive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grep: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct LogOutput {
    pub context: String,
    pub namespace: String,
    pub pods: Vec<String>,
    /// The lines, prefixed with `[pod] ` when there are several pods.
    pub text: String,
    pub lines: usize,
    /// Cut at 256 KiB, or more than 10 pods.
    pub truncated: bool,
}

/// The most log text returned.
const LOG_MAX: usize = 256 * 1024;
/// The most pods of a workload read.
const LOG_PODS: usize = 10;

#[derive(Debug)]
pub struct LogRead;

impl Action for LogRead {
    const ID: &'static str = "log.read";
    const TITLE: &'static str = "Read Logs";
    const DESCRIPTION: &'static str = "Returns the last lines of a pod's or a workload's \
        (`deployment/api`) logs, with `tail`, `since`, `previous` and `grep`; on a prod context \
        it asks the user first (logs can hold secrets). A bounded snapshot, never a stream.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = LogInput;
    type Output = LogOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: LogInput,
    ) -> BoxFuture<'static, Result<LogOutput, ActionError>> {
        run!({
            let conn = open(&cx, &input.on.context).await?;
            let ns = input.on.namespace(&conn).to_owned();
            let (pods, mut truncated) = log_pods(&conn, &ns, &input.name).await?;
            let since = match &input.since {
                Some(s) => Some(
                    i64::try_from(
                        windlass_core::policy::parse_duration(s)
                            .ok_or_else(|| {
                                ActionError::invalid_input(format!(
                                    "since {s:?}: expected a duration like 30s, 10m or 2h"
                                ))
                            })?
                            .as_secs(),
                    )
                    .unwrap_or(i64::MAX),
                ),
                None => None,
            };
            let params = LogParams {
                container: input.container.clone(),
                tail_lines: Some(i64::from(input.tail.unwrap_or(200).clamp(1, 5000))),
                since_seconds: since,
                previous: input.previous,
                limit_bytes: Some(i64::try_from(LOG_MAX).unwrap_or(i64::MAX)),
                ..LogParams::default()
            };
            let api: kube::Api<k8s_openapi::api::core::v1::Pod> =
                kube::Api::namespaced(conn.client.clone(), &ns);
            let grep = input.grep.as_ref().map(|g| g.to_lowercase());
            let mut text = String::new();
            let mut lines = 0;
            for pod in &pods {
                let logs = api.logs(pod, &params).await.map_err(kube_error)?;
                for line in logs.lines() {
                    if grep
                        .as_ref()
                        .is_some_and(|g| !line.to_lowercase().contains(g))
                    {
                        continue;
                    }
                    if text.len() + line.len() > LOG_MAX {
                        truncated = true;
                        break;
                    }
                    if pods.len() > 1 {
                        text.push_str(&format!("[{pod}] "));
                    }
                    text.push_str(line);
                    text.push('\n');
                    lines += 1;
                }
            }
            Ok(LogOutput {
                context: conn.info.name.clone(),
                namespace: ns,
                pods,
                text,
                lines,
                truncated,
            })
        })
    }
}

/// The pods of `name`: one pod, or a workload's (`kind/name`).
async fn log_pods(conn: &Conn, ns: &str, name: &str) -> Result<(Vec<String>, bool), ActionError> {
    let Some((kind, workload)) = name.split_once('/') else {
        return Ok((vec![name.to_owned()], false));
    };
    let kind = conn.kind(kind).await?;
    if kind.kind() == "Pod" {
        return Ok((vec![workload.to_owned()], false));
    }
    let object = conn
        .api(&kind, Some(ns))
        .get(workload)
        .await
        .map_err(kube_error)?;
    let labels = object
        .data
        .pointer("/spec/selector/matchLabels")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            ActionError::invalid_input(format!(
                "{name} has no pod selector (spec.selector.matchLabels)"
            ))
        })?;
    let selector = labels
        .iter()
        .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
        .collect::<Vec<_>>()
        .join(",");
    let pods = crate::kinds::builtin("Pod").ok_or_else(|| ActionError::internal("no Pod kind"))?;
    let mut names = ops::matching(conn, &pods, Some(ns), &selector).await?;
    names.sort();
    if names.is_empty() {
        return Err(ActionError::not_found(format!("{name} has no pods")));
    }
    let truncated = names.len() > LOG_PODS;
    names.truncate(LOG_PODS);
    Ok((names, truncated))
}

// ------------------------------------------------------------------ events

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct EventInput {
    #[serde(flatten)]
    pub on: On,
    /// Every namespace instead of one.
    #[serde(default)]
    pub all_namespaces: bool,
    /// Only one object's: `deployment/api`, `pod/api-123`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<String>,
    /// The newest this many (default 100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug)]
pub struct EventList;

impl Action for EventList {
    const ID: &'static str = "event.list";
    const TITLE: &'static str = "List Events";
    const DESCRIPTION: &'static str = "Lists recent events (type, reason, object, message, \
        age), oldest first, in a namespace, all of them, or for one object.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = EventInput;
    type Output = TableOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: EventInput,
    ) -> BoxFuture<'static, Result<TableOutput, ActionError>> {
        run!({
            let conn = open(&cx, &input.on.context).await?;
            let ns = (!input.all_namespaces).then(|| input.on.namespace(&conn).to_owned());
            let object = match &input.object {
                Some(o) => {
                    let (kind, name) = o.split_once('/').ok_or_else(|| {
                        ActionError::invalid_input(
                            "object: expected kind/name, like deployment/api",
                        )
                    })?;
                    Some((conn.kind(kind).await?.kind().to_owned(), name.to_owned()))
                }
                None => None,
            };
            events(
                &conn,
                ns.as_deref(),
                object.as_ref().map(|(k, n)| (k.as_str(), n.as_str())),
                input.limit.unwrap_or(100).clamp(1, 1000) as usize,
            )
            .await
        })
    }
}

/// Events (of one object, if given), oldest first, the newest `limit`.
async fn events(
    conn: &Conn,
    ns: Option<&str>,
    object: Option<(&str, &str)>,
    limit: usize,
) -> Result<TableOutput, ActionError> {
    let kind =
        crate::kinds::builtin("Event").ok_or_else(|| ActionError::internal("no Event kind"))?;
    let mut params = ListParams::default();
    let fields = object.map(|(k, n)| format!("involvedObject.kind={k},involvedObject.name={n}"));
    if let Some(f) = &fields {
        params = params.fields(f);
    }
    let list = conn
        .api(&kind, ns)
        .list(&params)
        .await
        .map_err(kube_error)?;
    let mut items: Vec<Value> = list.items.iter().map(ops::shown).collect();
    // The fake API ignores field selectors; filter here too.
    if let Some((k, n)) = object {
        items.retain(|e| {
            e.pointer("/involvedObject/kind").and_then(Value::as_str) == Some(k)
                && e.pointer("/involvedObject/name").and_then(Value::as_str) == Some(n)
        });
    }
    let when = |e: &Value| {
        [
            "/lastTimestamp",
            "/eventTime",
            "/metadata/creationTimestamp",
        ]
        .iter()
        .find_map(|p| e.pointer(p).and_then(Value::as_str))
        .and_then(table::parse_rfc3339)
        .unwrap_or(0)
    };
    items.sort_by_key(|e| when(e));
    let truncated = items.len() > limit;
    let skip = items.len().saturating_sub(limit);
    let now = SystemTime::now();
    let wide = ns.is_none();
    let mut columns: Vec<String> = Vec::new();
    if wide {
        columns.push("NAMESPACE".into());
    }
    columns.extend(table::columns("Event").iter().map(|c| (*c).to_owned()));
    let rows = items
        .iter()
        .skip(skip)
        .map(|e| {
            let mut row = Vec::new();
            if wide {
                row.push(
                    e.pointer("/metadata/namespace")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                );
            }
            row.extend(table::row("Event", e, now));
            row
        })
        .collect();
    Ok(TableOutput {
        context: conn.info.name.clone(),
        kind: "Event".into(),
        namespace: ns.map(str::to_owned),
        columns,
        rows,
        truncated,
    })
}

// ------------------------------------------------------------ diff, apply

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DiffInput {
    #[serde(flatten)]
    pub on: On,
    /// YAML (one or more `---` documents) or JSON. Objects without a
    /// namespace go to `namespace`.
    pub manifest: String,
    /// Take over fields another manager owns (server-side apply conflicts).
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ApplyInput {
    #[serde(flatten)]
    pub on: On,
    /// YAML (one or more `---` documents) or JSON. Objects without a
    /// namespace go to `namespace`.
    pub manifest: String,
    /// Only a server-side dry run: returns the diff, changes nothing, needs
    /// no approval. Do this first.
    #[serde(default)]
    pub dry_run: bool,
    /// Take over fields another manager owns (server-side apply conflicts).
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ApplyOutput {
    pub context: String,
    /// Nothing was changed.
    pub dry_run: bool,
    pub objects: Vec<ObjectChange>,
    /// `create deployment/api: +30 −0 lines`.
    pub summary: String,
    /// The unified diff against the live objects (Secret values masked).
    pub diff: String,
}

async fn apply_manifest(
    cx: &ActionContext,
    on: &On,
    manifest: &str,
    commit: bool,
    force: bool,
) -> Result<ApplyOutput, ActionError> {
    let conn = open(cx, &on.context).await?;
    let docs = crate::manifest::parse(manifest)
        .map_err(|e| ActionError::invalid_input(format!("the manifest doesn't parse: {e}")))?;
    let ns = on.namespace(&conn).to_owned();
    let planned = ops::place(&conn, docs, &ns).await?;
    let preview = ops::apply(&conn, &planned, commit, force).await?;
    Ok(ApplyOutput {
        context: conn.info.name.clone(),
        dry_run: !commit,
        summary: preview.summary(),
        objects: preview.objects,
        diff: preview.diff.text,
    })
}

#[derive(Debug)]
pub struct ResourceDiff;

impl Action for ResourceDiff {
    const ID: &'static str = "resource.diff";
    const TITLE: &'static str = "Diff Manifest";
    const DESCRIPTION: &'static str = "Server-side dry-run applies a manifest and returns the \
        unified diff against the live objects (what `resource.apply` would change). Changes \
        nothing.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = DiffInput;
    type Output = ApplyOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: DiffInput,
    ) -> BoxFuture<'static, Result<ApplyOutput, ActionError>> {
        run!(apply_manifest(&cx, &input.on, &input.manifest, false, input.force).await)
    }
}

#[derive(Debug)]
pub struct ResourceApply;

impl Action for ResourceApply {
    const ID: &'static str = "resource.apply";
    const TITLE: &'static str = "Apply Manifest";
    const DESCRIPTION: &'static str = "Server-side applies a manifest (YAML or JSON); call it \
        with `dry_run: true` first, which returns the diff against the live objects, changes \
        nothing and needs no approval. A real apply (field manager capstan) asks the user, \
        showing that diff; on a prod context it asks every time, and protected namespaces \
        (kube-system...) are refused.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = ApplyInput;
    type Output = ApplyOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: ApplyInput,
    ) -> BoxFuture<'static, Result<ApplyOutput, ActionError>> {
        run!(apply_manifest(&cx, &input.on, &input.manifest, !input.dry_run, input.force).await)
    }
}

// ----------------------------------------------------------------- delete

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeleteInput {
    #[serde(flatten)]
    pub on: On,
    /// A kind, plural or short name.
    pub kind: String,
    /// The object's name (or give `selector`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A label selector: every object it matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeleteOutput {
    pub context: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    pub deleted: Vec<String>,
}

#[derive(Debug)]
pub struct ResourceDelete;

impl Action for ResourceDelete {
    const ID: &'static str = "resource.delete";
    const TITLE: &'static str = "Delete Resource";
    const DESCRIPTION: &'static str = "Deletes an object by name, or the objects a label \
        selector matches. Agents: asks the user; never allowed on a prod context or in a \
        protected namespace.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = DeleteInput;
    type Output = DeleteOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: DeleteInput,
    ) -> BoxFuture<'static, Result<DeleteOutput, ActionError>> {
        run!({
            let conn = open(&cx, &input.on.context).await?;
            let kind = conn.kind(&input.kind).await?;
            let ns = kind
                .namespaced
                .then(|| input.on.namespace(&conn).to_owned());
            let names = match (&input.name, &input.selector) {
                (Some(name), None) => vec![name.clone()],
                (None, Some(selector)) => {
                    let names = ops::matching(&conn, &kind, ns.as_deref(), selector).await?;
                    // More than the user approved: decide again.
                    if let Some(approved) = cx.approved_target::<KubeTarget>().and_then(|t| t.count)
                        && names.len() > approved
                    {
                        return Err(ActionError::conflict(format!(
                            "the selector now matches {} objects, not {approved}; try again",
                            names.len()
                        )));
                    }
                    names
                }
                _ => {
                    return Err(ActionError::invalid_input(
                        "give either `name` or `selector`",
                    ));
                }
            };
            let deleted = ops::delete(&conn, &kind, ns.as_deref(), &names).await?;
            if deleted.is_empty() && input.name.is_some() {
                return Err(ActionError::not_found(format!(
                    "{} {} not found",
                    kind.kind().to_ascii_lowercase(),
                    names.join(", ")
                )));
            }
            Ok(DeleteOutput {
                context: conn.info.name.clone(),
                kind: kind.kind().to_owned(),
                namespace: ns,
                deleted,
            })
        })
    }
}

// ---------------------------------------------------------------- workloads

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ScaleInput {
    #[serde(flatten)]
    pub on: On,
    /// `deployment`, `statefulset` or `replicaset`.
    pub kind: String,
    pub name: String,
    #[schemars(range(max = 10000))]
    pub replicas: u32,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ScaleOutput {
    pub context: String,
    pub namespace: String,
    pub kind: String,
    pub name: String,
    pub from: i32,
    pub to: i32,
}

#[derive(Debug)]
pub struct WorkloadScale;

impl Action for WorkloadScale {
    const ID: &'static str = "workload.scale";
    const TITLE: &'static str = "Scale Workload";
    const DESCRIPTION: &'static str = "Sets a Deployment's, StatefulSet's or ReplicaSet's \
        replicas. Agents: asks the user, showing from → to.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = ScaleInput;
    type Output = ScaleOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: ScaleInput,
    ) -> BoxFuture<'static, Result<ScaleOutput, ActionError>> {
        run!({
            let conn = open(&cx, &input.on.context).await?;
            let kind = ops::workload_kind(&conn, &input.kind, ops::SCALABLE).await?;
            let ns = input.on.namespace(&conn).to_owned();
            let from = ops::replicas(&conn, &kind, &ns, &input.name).await?;
            let to = i32::try_from(input.replicas)
                .map_err(|_| ActionError::invalid_input("too many replicas"))?;
            ops::scale(&conn, &kind, &ns, &input.name, to).await?;
            Ok(ScaleOutput {
                context: conn.info.name.clone(),
                namespace: ns,
                kind: kind.kind().to_owned(),
                name: input.name,
                from,
                to,
            })
        })
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct RestartInput {
    #[serde(flatten)]
    pub on: On,
    /// `deployment`, `statefulset` or `daemonset`.
    pub kind: String,
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct RestartOutput {
    pub context: String,
    pub namespace: String,
    pub kind: String,
    pub name: String,
    pub restarted_at: String,
}

#[derive(Debug)]
pub struct WorkloadRestart;

impl Action for WorkloadRestart {
    const ID: &'static str = "workload.restart";
    const TITLE: &'static str = "Restart Workload";
    const DESCRIPTION: &'static str = "Rollout restart of a Deployment, StatefulSet or \
        DaemonSet (new pods replace the old ones). Agents: asks the user.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = RestartInput;
    type Output = RestartOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: RestartInput,
    ) -> BoxFuture<'static, Result<RestartOutput, ActionError>> {
        run!({
            let conn = open(&cx, &input.on.context).await?;
            let kind = ops::workload_kind(&conn, &input.kind, ops::RESTARTABLE).await?;
            let ns = input.on.namespace(&conn).to_owned();
            let restarted_at = ops::restart(&conn, &kind, &ns, &input.name).await?;
            Ok(RestartOutput {
                context: conn.info.name.clone(),
                namespace: ns,
                kind: kind.kind().to_owned(),
                name: input.name,
                restarted_at,
            })
        })
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct UndoInput {
    #[serde(flatten)]
    pub on: On,
    /// The Deployment.
    pub name: String,
    /// The revision to go back to (default: the one before the current).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_revision: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct UndoOutput {
    pub context: String,
    pub namespace: String,
    pub name: String,
    pub from_revision: u64,
    pub to_revision: u64,
    /// `revision 3 → 2, images api:1.43 → api:1.42`.
    pub summary: String,
}

#[derive(Debug)]
pub struct RolloutUndo;

impl Action for RolloutUndo {
    const ID: &'static str = "rollout.undo";
    const TITLE: &'static str = "Undo Rollout";
    const DESCRIPTION: &'static str = "Rolls a Deployment back to its previous revision (or \
        `to_revision`). Agents: asks the user, showing the revisions and images.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = UndoInput;
    type Output = UndoOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: UndoInput,
    ) -> BoxFuture<'static, Result<UndoOutput, ActionError>> {
        run!({
            let conn = open(&cx, &input.on.context).await?;
            let ns = input.on.namespace(&conn).to_owned();
            let plan = ops::undo_plan(&conn, &ns, &input.name, input.to_revision).await?;
            ops::undo(&conn, &ns, &input.name, &plan).await?;
            Ok(UndoOutput {
                context: conn.info.name.clone(),
                namespace: ns,
                name: input.name,
                from_revision: plan.from_revision,
                to_revision: plan.to_revision,
                summary: plan.summary(),
            })
        })
    }
}
