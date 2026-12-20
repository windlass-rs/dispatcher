//! Where workspace secrets may be sent ([`SecretHosts`], ARCHITECTURE.md §5
//! "Secrets" and §9): the check `request.send` and `network.diagnose` run
//! on an agent's send, the record a user's send makes, and the
//! `secret.list_hosts` / `secret.revoke_host` actions.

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
/// carries (`uses`), in `workspace_id`'s environment `environment`.
pub(super) fn destinations(
    workspace_id: &str,
    environment: Option<&str>,
    url: &str,
    uses: &[SecretUse],
) -> Vec<SecretHost> {
    let Some(environment) = environment.filter(|_| !workspace_id.is_empty()) else {
        return Vec::new();
    };
    let mut hosts: Vec<SecretHost> = uses
        .iter()
        .map(|u| {
            let origin = match &u.destination {
                SecretDestination::Request => origin_of(url),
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

/// Before an agent's or MCP client's send: asks the user, every time, when
/// a secret would go somewhere the user never sent it. Nothing is
/// remembered for the session; "allow for session" (shown as saving the
/// host) records the host for those secrets in the user's file instead.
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
    if unbound.is_empty() {
        return Ok(());
    }
    let prompt = prompt(caller, &hosts, &unbound, target);
    let key = grant_key(&unbound);
    let ask = AskRequest {
        prompt: prompt.clone(),
        scope: GrantScope::Key(key.clone()),
        context: Some(ApprovalContext {
            rule: SECRET_HOSTS_RULE.to_owned(),
            reason: REASON.to_owned(),
            target: target.cloned().map(Into::into),
        }),
    };
    let Some(broker) = cx.services().get::<ApprovalBroker>() else {
        return Err(ActionError::approval_required(prompt.clone())
            .with_details(json!({ "prompt": prompt, "rule": SECRET_HOSTS_RULE })));
    };
    let action = cx.action().as_str().to_owned();
    let invocation = cx.invocation_id();
    let call = AskFor {
        caller,
        action: &action,
        input,
        invocation: Some(&invocation),
    };
    broker
        .ask_for(cx.event_sink(), call, ask, cx.cancellation())
        .await?;
    // "Allow for session" left a grant under `key`: the user wants these
    // hosts saved. Turn it into bindings and drop the grant, so nothing is
    // remembered for the session.
    if let Some(user) = take_grant(&broker, caller, &action, &key) {
        for host in unbound.iter().filter(|h| h.origin != UNKNOWN) {
            if let Err(e) = hosts.bind(&user, host) {
                tracing::warn!(error = %e, "cannot save the host the user allowed for a secret");
            }
        }
    }
    Ok(())
}

/// Removes the session grants of `caller` for `action` under `key`; returns
/// who answered, if there was one.
fn take_grant(broker: &ApprovalBroker, caller: &Caller, action: &str, key: &str) -> Option<Caller> {
    let mut answered = None;
    for grant in broker.grants() {
        if grant.caller == *caller && grant.action == action && grant.scope.as_deref() == Some(key)
        {
            broker.revoke(&grant.grant_id);
            answered = Some(grant.granted_by);
        }
    }
    answered.filter(Caller::acts_for_user)
}

fn names(hosts: &[&SecretHost]) -> Vec<String> {
    let mut names: Vec<String> = hosts.iter().map(|h| h.name.clone()).collect();
    names.dedup();
    names
}

fn origins(hosts: &[&SecretHost]) -> Vec<String> {
    let mut origins: Vec<String> = hosts.iter().map(|h| h.origin.clone()).collect();
    origins.sort();
    origins.dedup();
    origins
}

/// What "allow for session" covers here: saving the hosts.
fn grant_key(unbound: &[&SecretHost]) -> String {
    let env = unbound.first().map_or("", |h| h.environment.as_str());
    let workspace = unbound.first().map_or("", |h| h.workspace_id.as_str());
    sanitize(
        &format!(
            "sending {} ({env}) to {} from now on, saved until `dispatch secret hosts --revoke` \
             (workspace {workspace})",
            names(unbound).join(", "),
            origins(unbound).join(", ")
        ),
        500,
    )
}

/// `MCP client "c" wants to send the secret token to https://evil.example
/// (you sent it to https://api.example.com only), in environment dev
/// (workspace "Shop"). Asked by fixed:secret-hosts: ...`
fn prompt(
    caller: &Caller,
    hosts: &SecretHosts,
    unbound: &[&SecretHost],
    target: Option<&RequestTarget>,
) -> String {
    let parts: Vec<String> = unbound
        .iter()
        .map(|h| {
            let before = hosts.origins(&h.workspace_id, &h.environment, &h.name);
            let was = if before.is_empty() {
                "you haven't sent it anywhere yet".to_owned()
            } else {
                format!("you sent it to {} only", before.join(", "))
            };
            format!("{} to {} ({was})", h.name, h.origin)
        })
        .collect();
    let secrets = if unbound.len() == 1 {
        "the secret"
    } else {
        "the secrets"
    };
    let env = unbound.first().map_or("", |h| h.environment.as_str());
    let workspace = target
        .and_then(|t| t.workspace.as_deref())
        .map(|w| format!(" (workspace {w:?})"))
        .unwrap_or_default();
    sanitize(
        &format!(
            "{} wants to send {secrets} {} in environment {env}{workspace}. Asked by \
             {SECRET_HOSTS_RULE}: {REASON}. Allow for session saves the host for {}.",
            caller_label(caller),
            parts.join("; "),
            if unbound.len() == 1 { "it" } else { "them" }
        ),
        900,
    )
}

// ---- secret.list_hosts / secret.revoke_host --------------------------------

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
            let origin = input
                .origin
                .as_deref()
                .map(|o| origin_of(o).unwrap_or_else(|| o.trim_end_matches('/').to_owned()));
            let revoked = hosts
                .revoke(cx.caller(), |h| {
                    matches(
                        h,
                        Some(&input.workspace_id),
                        input.env.as_deref(),
                        input.name.as_deref(),
                    ) && origin.as_deref().is_none_or(|o| h.origin == o)
                })
                .map_err(|e| match e {
                    windlass_core::trusted::TrustError::NotTheUser => {
                        ActionError::denied(e.to_string())
                    }
                    windlass_core::trusted::TrustError::Io(_) => ActionError::failed(e.to_string()),
                })?;
            Ok(RevokeSecretHostOutput { revoked })
        }
        .boxed()
    }
}
