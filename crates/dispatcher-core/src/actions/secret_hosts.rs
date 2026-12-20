//! Where workspace secrets may be sent ([`SecretHosts`], ARCHITECTURE.md §5
//! "Secrets" and §9): the check `request.send` and `network.diagnose` run
//! on an agent's send, the record a user's send makes, and the
//! `secret.list_hosts` / `secret.add_host` / `secret.revoke_host` actions.

use futures::future::{BoxFuture, FutureExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::action::{
    Action, ActionContext, ActionError, ApprovalBroker, ApprovalContext, AskFor, AskRequest,
    Caller, GrantScope, SideEffect,
};
use crate::interpolate::{SecretDestination, SecretUse};
use crate::policy::{RequestTarget, SecretHost, SecretHosts, caller_label, origin_of, sanitize};

/// The rule an approval about a secret's destination names.
pub const SECRET_HOSTS_RULE: &str = "fixed:secret-hosts";

/// The origin of a destination that has none (never bound).
const UNKNOWN: &str = "(unknown)";

const REASON: &str = "agents may send a secret only to hosts you sent it to yourself";

/// The destinations of the workspace secrets a prepared request to `url`
/// carries (`uses`), in `workspace_id`'s environment `environment`. A
/// request to a cluster service through a Capstan forward goes to
/// `service` (its identity), whatever local port `url` names.
pub(super) fn destinations(
    workspace_id: &str,
    environment: Option<&str>,
    url: &str,
    service: Option<&str>,
    uses: &[SecretUse],
) -> Vec<SecretHost> {
    let Some(environment) = environment.filter(|_| !workspace_id.is_empty()) else {
        return Vec::new();
    };
    let mut hosts: Vec<SecretHost> = uses
        .iter()
        .map(|u| {
            let origin = match &u.destination {
                SecretDestination::Request => match service {
                    Some(service) => Some(service.to_owned()),
                    None => origin_of(url),
                },
                SecretDestination::Proxy(origin) => Some(origin.clone()),
            };
            SecretHost {
                workspace_id: workspace_id.to_owned(),
                environment: environment.to_owned(),
                name: u.name.clone(),
                // A destination without an origin is never bound: an agent
                // is always asked about it.
                origin: origin.unwrap_or_else(|| UNKNOWN.to_owned()),
            }
        })
        .collect();
    hosts.sort();
    hosts.dedup();
    hosts
}

/// After a send by the user's own clients: records where its secrets went.
/// Never refuses (a binding that can't be saved only means an agent is asked
/// later).
pub(super) fn record_user_send(cx: &ActionContext, sent: &[SecretHost]) {
    if !cx.caller().acts_for_user() || sent.is_empty() {
        return;
    }
    let Some(hosts) = cx.services().get::<SecretHosts>() else {
        return;
    };
    for host in sent.iter().filter(|h| h.origin != UNKNOWN) {
        if let Err(e) = hosts.bind(cx.caller(), host) {
            tracing::warn!(error = %e, "cannot record where a secret was sent");
        }
    }
}

/// Before an agent's or MCP client's send: asks the user before a secret
/// goes somewhere the user never sent it, one prompt per secret and origin.
/// "Allow for session" is the broker's own session grant, keyed by the
/// workspace, environment, secret and origin: in memory, for this caller,
/// gone when the daemon (or embedded host) stops. Nothing is written to the
/// bindings file: only the user's own sends and `secret.add_host` do that.
/// Without a broker, fails with `approval_required`; with one that can't
/// ask anybody, `denied` (an agent CLI exits 3).
pub(super) async fn guard_agent_send(
    cx: &ActionContext,
    input: &Value,
    needed: &[SecretHost],
    target: Option<&RequestTarget>,
) -> Result<(), ActionError> {
    let caller = cx.caller();
    if !caller.is_agent() || needed.is_empty() {
        return Ok(());
    }
    let Some(hosts) = cx.services().get::<SecretHosts>() else {
        return Ok(());
    };
    let unbound: Vec<&SecretHost> = needed
        .iter()
        .filter(|h| !hosts.is_bound(&h.workspace_id, &h.environment, &h.name, &h.origin))
        .collect();
    let broker = cx.services().get::<ApprovalBroker>();
    let action = cx.action().as_str().to_owned();
    let invocation = cx.invocation_id();
    for host in unbound {
        let prompt = prompt(caller, &hosts, host, target);
        let Some(broker) = &broker else {
            return Err(ActionError::approval_required(prompt.clone())
                .with_details(json!({ "prompt": prompt, "rule": SECRET_HOSTS_RULE })));
        };
        let ask = AskRequest {
            prompt,
            // A destination without an origin is never remembered.
            scope: if host.origin == UNKNOWN {
                GrantScope::Never
            } else {
                GrantScope::Key(grant_key(host))
            },
            context: Some(ApprovalContext {
                rule: SECRET_HOSTS_RULE.to_owned(),
                reason: REASON.to_owned(),
                target: target.cloned().map(Into::into),
            }),
        };
        let call = AskFor {
            caller,
            action: &action,
            input,
            invocation: Some(&invocation),
        };
        broker
            .ask_for(cx.event_sink(), call, ask, cx.cancellation())
            .await?;
    }
    Ok(())
}

/// What "allow for session" covers: this secret to this origin, until the
/// daemon restarts.
fn grant_key(host: &SecretHost) -> String {
    sanitize(
        &format!(
            "sending secret {} ({}) to {} until Dispatcher restarts (workspace {})",
            host.name, host.environment, host.origin, host.workspace_id
        ),
        500,
    )
}

/// `MCP client "c" wants to send the secret token to https://evil.example
/// (you sent it to https://api.example.com only) in environment dev
/// (workspace "Shop"). Asked by fixed:secret-hosts: .... To always allow
/// this host, run `dispatch secret hosts token --env dev --add ...`.`
fn prompt(
    caller: &Caller,
    hosts: &SecretHosts,
    host: &SecretHost,
    target: Option<&RequestTarget>,
) -> String {
    let before = hosts.origins(&host.workspace_id, &host.environment, &host.name);
    let was = if before.is_empty() {
        "you haven't sent it anywhere yet".to_owned()
    } else {
        format!("you sent it to {} only", before.join(", "))
    };
    let workspace = target
        .and_then(|t| t.workspace.as_deref())
        .map(|w| format!(" (workspace {w:?})"))
        .unwrap_or_default();
    sanitize(
        &format!(
            "{} wants to send the secret {} to {} ({was}) in environment {}{workspace}. Asked \
             by {SECRET_HOSTS_RULE}: {REASON}. To always allow this host, run `dispatch secret \
             hosts {} --env {} --add {}`.",
            caller_label(caller),
            host.name,
            host.origin,
            host.environment,
            host.name,
            host.environment,
            host.origin,
        ),
        900,
    )
}

// ---- secret.list_hosts / secret.add_host / secret.revoke_host -------------

/// Input of `secret.list_hosts`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListSecretHostsInput {
    /// Only this workspace's secrets (its id). Default: every workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    /// Only this environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    /// Only this secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Output of `secret.list_hosts`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListSecretHostsOutput {
    /// Where each secret may be sent, sorted by workspace, environment, name
    /// and origin.
    pub hosts: Vec<SecretHost>,
}

fn matches(
    h: &SecretHost,
    workspace_id: Option<&str>,
    env: Option<&str>,
    name: Option<&str>,
) -> bool {
    workspace_id.is_none_or(|w| h.workspace_id == w)
        && env.is_none_or(|e| h.environment == e)
        && name.is_none_or(|n| h.name == n)
}

/// `secret.list_hosts`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ListSecretHosts;

impl Action for ListSecretHosts {
    const ID: &'static str = "secret.list_hosts";
    const TITLE: &'static str = "List Secret Hosts";
    const DESCRIPTION: &'static str = "List where each workspace secret may be sent: the \
origins (scheme, host and port) the user sent it to. A send by an agent or MCP client that would \
take a secret anywhere else asks the user first, every time. Never returns values.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = ListSecretHostsInput;
    type Output = ListSecretHostsOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: ListSecretHostsInput,
    ) -> BoxFuture<'static, Result<ListSecretHostsOutput, ActionError>> {
        async move {
            let hosts = cx.service::<SecretHosts>()?;
            Ok(ListSecretHostsOutput {
                hosts: hosts
                    .list()
                    .into_iter()
                    .filter(|h| {
                        matches(
                            h,
                            input.workspace_id.as_deref(),
                            input.env.as_deref(),
                            input.name.as_deref(),
                        )
                    })
                    .collect(),
            })
        }
        .boxed()
    }
}

/// Input of `secret.revoke_host`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeSecretHostInput {
    /// The workspace id.
    pub workspace_id: String,
    /// Only this environment. Default: every environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    /// Only this secret. Default: every secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Only this origin (`https://api.example.com`) or URL. Default: every
    /// origin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

/// Output of `secret.revoke_host`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RevokeSecretHostOutput {
    /// The bindings removed.
    pub revoked: Vec<SecretHost>,
}

/// `secret.revoke_host`.
#[derive(Debug, Clone, Copy, Default)]
pub struct RevokeSecretHost;

impl Action for RevokeSecretHost {
    const ID: &'static str = "secret.revoke_host";
    const TITLE: &'static str = "Revoke Secret Host";
    const DESCRIPTION: &'static str = "Forget origins a workspace secret may be sent to (see \
secret.list_hosts): an agent's or MCP client's send there asks again, until the user sends it \
there or allows it. Filters by environment, secret name and origin. Only the user's own clients \
(app, CLI) may call this.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = RevokeSecretHostInput;
    type Output = RevokeSecretHostOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: RevokeSecretHostInput,
    ) -> BoxFuture<'static, Result<RevokeSecretHostOutput, ActionError>> {
        async move {
            let hosts = cx.service::<SecretHosts>()?;
            let origin = input.origin.as_deref().map(|o| {
                crate::model::ServiceRef::parse_identity(o)
                    .or_else(|| origin_of(o))
                    .unwrap_or_else(|| o.trim_end_matches('/').to_owned())
            });
            let revoked = hosts
                .revoke(cx.caller(), |h| {
                    matches(
                        h,
                        Some(&input.workspace_id),
                        input.env.as_deref(),
                        input.name.as_deref(),
                    ) && origin.as_deref().is_none_or(|o| h.origin == o)
                })
                .map_err(trust_error)?;
            Ok(RevokeSecretHostOutput { revoked })
        }
        .boxed()
    }
}

/// Input of `secret.add_host`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddSecretHostInput {
    /// The workspace id.
    pub workspace_id: String,
    /// The environment key.
    pub env: String,
    /// The secret's name.
    pub name: String,
    /// The origin (`https://api.example.com`) or a URL on it.
    pub origin: String,
}

/// Output of `secret.add_host`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AddSecretHostOutput {
    /// The binding.
    pub host: SecretHost,
    /// `false` when it was recorded already.
    pub added: bool,
}

/// `secret.add_host`.
#[derive(Debug, Clone, Copy, Default)]
pub struct AddSecretHost;

impl Action for AddSecretHost {
    const ID: &'static str = "secret.add_host";
    const TITLE: &'static str = "Add Secret Host";
    const DESCRIPTION: &'static str = "Allow a workspace secret to be sent to an origin \
(scheme, host and port) from now on, as if the user had sent it there: agents' and MCP \
clients' sends there no longer ask about it (see secret.list_hosts). Only the user's own \
clients (app, CLI) may call this.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = AddSecretHostInput;
    type Output = AddSecretHostOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: AddSecretHostInput,
    ) -> BoxFuture<'static, Result<AddSecretHostOutput, ActionError>> {
        async move {
            let hosts = cx.service::<SecretHosts>()?;
            let field_error = |path: &str, message: String| {
                ActionError::invalid_input(message.clone())
                    .with_details(json!([{ "path": path, "message": message }]))
            };
            for (path, value) in [
                ("/workspace_id", &input.workspace_id),
                ("/env", &input.env),
                ("/name", &input.name),
            ] {
                if value.trim().is_empty() {
                    return Err(field_error(path, "must not be empty".to_owned()));
                }
            }
            let raw = input.origin.trim();
            let url = if raw.contains("://") {
                raw.to_owned()
            } else {
                format!("https://{raw}")
            };
            // A cluster service an environment's `[forwards]` reach is bound
            // by its identity.
            let origin = crate::model::ServiceRef::parse_identity(raw)
                .or_else(|| {
                    origin_of(&url)
                        .filter(|o| o.starts_with("http://") || o.starts_with("https://"))
                })
                .ok_or_else(|| {
                    field_error(
                        "/origin",
                        format!(
                            "{:?} is not an http(s) origin: write it like https://api.example.com",
                            input.origin
                        ),
                    )
                })?;
            let host = SecretHost {
                workspace_id: input.workspace_id,
                environment: input.env,
                name: input.name,
                origin,
            };
            let added = hosts.bind(cx.caller(), &host).map_err(trust_error)?;
            Ok(AddSecretHostOutput { host, added })
        }
        .boxed()
    }
}

fn trust_error(e: windlass_core::trusted::TrustError) -> ActionError {
    match e {
        windlass_core::trusted::TrustError::NotTheUser => ActionError::denied(e.to_string()),
        windlass_core::trusted::TrustError::Io(_) => ActionError::failed(e.to_string()),
    }
}
