//! Typed calls to Capstan over the app mesh (feature `client`).
//!
//! The calls go through Capstan's daemon, as `app:<caller>`: Capstan's own
//! policy decides (by default, as for any agent: a forward asks, on a prod
//! context every time), and its audit records them. Nothing here passes on
//! who asked the calling app, so a caller of that app gets no more from
//! Capstan than the app itself may have.

use serde_json::json;
use windlass_core::action::ActionError;
use windlass_protocol::RemoteAction;
use windlass_protocol::mesh::{Link, LinkError};

use crate::{
    APP, ContextListInput, ContextListOutput, ContextRow, ForwardInfo, ForwardInput, ForwardOutput,
    On, PortListInput, PortListOutput, ServiceRef,
};

/// `context.list`.
#[derive(Debug)]
pub struct ContextList;

impl RemoteAction for ContextList {
    const ID: &'static str = "context.list";
    type Input = ContextListInput;
    type Output = ContextListOutput;
}

/// `port.list`.
#[derive(Debug)]
pub struct PortList;

impl RemoteAction for PortList {
    const ID: &'static str = "port.list";
    type Input = PortListInput;
    type Output = PortListOutput;
}

/// `port.forward`.
#[derive(Debug)]
pub struct PortForward;

impl RemoteAction for PortForward {
    const ID: &'static str = "port.forward";
    type Input = ForwardInput;
    type Output = ForwardOutput;
}

/// How [`forward`] gets a forward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reuse {
    /// Use a running forward to the service if there is one (`port.list`,
    /// a read), else ask for one (`port.forward`). For calls the user made
    /// themselves.
    Running,
    /// Always go through `port.forward`, so Capstan's policy decides every
    /// time, even when a forward runs (it then returns that one). For calls
    /// an agent made: a forward the user opened is no shortcut past
    /// Capstan's approval.
    Ask,
}

/// Whether `forward` is a running forward to `service`.
pub fn is_forward_to(forward: &ForwardInfo, service: &ServiceRef) -> bool {
    forward.stopped.is_none()
        && forward.context == service.context.trim()
        && forward.namespace == service.namespace.trim()
        && forward.port == service.port
        && service.label().is_some_and(|l| l == forward.target)
}

/// A forward to `service`: a running one or a new one, as `reuse` says.
pub async fn forward(
    link: &Link,
    service: &ServiceRef,
    reuse: Reuse,
) -> Result<ForwardInfo, LinkError> {
    if reuse == Reuse::Running {
        let running = link
            .call::<PortList>(PortListInput {
                context: Some(service.context.trim().to_owned()),
                stopped: false,
            })
            .await?;
        if let Some(found) = running
            .forwards
            .into_iter()
            .find(|f| is_forward_to(f, service))
        {
            return Ok(found);
        }
    }
    let out = link
        .call::<PortForward>(ForwardInput {
            on: On {
                context: service.context.trim().to_owned(),
                namespace: Some(service.namespace.trim().to_owned()),
            },
            name: service.capstan.trim().to_owned(),
            port: Some(service.port),
            local_port: None,
            idle_timeout: None,
        })
        .await?;
    Ok(out.forward)
}

/// Capstan's view of context `name` (its prod tag, for one), or `None` when
/// the kubeconfig has no such context.
pub async fn context(link: &Link, name: &str) -> Result<Option<ContextRow>, LinkError> {
    let out = link
        .call::<ContextList>(ContextListInput { check: false })
        .await?;
    Ok(out.contexts.into_iter().find(|c| c.name == name.trim()))
}

/// How to start Capstan, for errors.
pub const START_HINT: &str = "start it with `capstan daemon start` (or open the Capstan app), \
    then retry; if `capstan` isn't installed, install it first";

/// A failed call to Capstan as an error for the calling app's action,
/// saying what to do: Capstan not running or unreachable is `failed` with
/// how to start it and `details.mesh`; Capstan's own answer (a denial, an
/// unknown context, a missing Service) passes through, its message
/// prefixed with `Capstan: ` when it doesn't name Capstan already.
pub fn into_action_error(error: LinkError, what: &str) -> ActionError {
    match error {
        LinkError::NotRunning { .. } => ActionError::failed(format!(
            "{what} needs Capstan, which isn't running: {START_HINT}"
        ))
        .with_details(json!({ "mesh": { "app": APP, "state": "not_running" } })),
        LinkError::Connect { source, .. } => ActionError::failed(format!(
            "{what} needs Capstan, which can't be reached ({source}): {START_HINT}"
        ))
        .with_details(json!({ "mesh": { "app": APP, "state": "unreachable" } })),
        LinkError::Action(mut e) => {
            if !e.message.contains("Capstan") && !e.message.contains("capstan") {
                e.message = format!("Capstan: {}", e.message);
            }
            e
        }
    }
}

/// The [`Link`] to Capstan for app `from`: in the windlass home's mesh, as
/// `app:<from>`; a process that isn't `from`'s advertised daemon (an
/// in-process copy run by a CLI) calls as `other:<from>`, the least
/// trusted caller.
pub fn link(from: &windlass_protocol::AppIdentity) -> Link {
    Link::new(APP, from).unverified_as(windlass_protocol::ClientInfo::new(
        from.name,
        windlass_protocol::ClientKind::Other,
        from.version,
    ))
}
