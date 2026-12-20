//! The actions that reach into pods: `pod.exec` (a command, non
//! interactive) and port forwards (`port.forward`, `port.list`,
//! `port.stop`).

use std::sync::Arc;
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use windlass_core::action::{Action, ActionContext, ActionError, RegistryError, SideEffect};
use windlass_core::text::caller_label;

use crate::Capstan;
use crate::actions::{On, OnExt, open};
use crate::exec::{self, Ending};
use crate::forward::{self, ForwardInfo, Forwards, Plan};
use crate::pods::{self, Named};

pub fn register(
    builder: &mut windlass_core::action::RegistryBuilder<Capstan>,
) -> Result<(), RegistryError> {
    builder
        .register(PodExec)?
        .register(PortForward)?
        .register(PortList)?
        .register(PortStop)?;
    Ok(())
}

macro_rules! run {
    ($body:expr) => {
        async move { $body }.boxed()
    };
}

/// The most bytes of stdout (and of stderr) a command returns.
pub const EXEC_MAX: usize = 64 * 1024;
/// How long a command may run by default.
pub const EXEC_TIMEOUT: Duration = Duration::from_secs(30);
/// The longest a command may run.
pub const EXEC_TIMEOUT_MAX: Duration = Duration::from_secs(10 * 60);

fn duration(
    text: Option<&str>,
    what: &str,
    default: Duration,
    max: Duration,
) -> Result<Duration, ActionError> {
    let Some(text) = text else {
        return Ok(default);
    };
    let d = windlass_core::policy::parse_duration(text)
        .filter(|d| !d.is_zero())
        .ok_or_else(|| {
            ActionError::invalid_input(format!(
                "{what} {text:?}: expected a duration like 30s, 10m or 2h"
            ))
        })?;
    if d > max {
        return Err(ActionError::invalid_input(format!(
            "{what} {text:?}: at most {}",
            forward::words(max)
        )));
    }
    Ok(d)
}

// --------------------------------------------------------------------- exec

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ExecInput {
    #[serde(flatten)]
    pub on: On,
    /// A pod, or one running pod of a workload or Service:
    /// `deployment/api`, `svc/api`.
    pub name: String,
    /// The container (default: the pod's default one, else its first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    /// The program and its arguments, run directly (no shell): `["ls",
    /// "-la", "/app"]`; for a pipeline, `["sh", "-c", "ps aux | grep
    /// node"]`.
    #[schemars(length(min = 1))]
    pub command: Vec<String>,
    /// Text for the command's stdin (never kept in the audit log).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdin: Option<String>,
    /// How long it may run: `30s` (default), at most `10m`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ExecOutput {
    pub context: String,
    pub namespace: String,
    pub pod: String,
    pub container: String,
    /// The command line (credential-looking arguments masked).
    pub command: String,
    /// Its exit code; absent when it timed out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// What it printed (Secret values masked), at most 64 KiB.
    pub stdout: String,
    pub stderr: String,
    /// A stream was cut at 64 KiB.
    pub truncated: bool,
    /// It ran out of time (the output is what came before).
    pub timed_out: bool,
    /// How many Secret values (or credential-looking values) were masked.
    pub masked: usize,
}

#[derive(Debug)]
pub struct PodExec;

impl Action for PodExec {
    const ID: &'static str = "pod.exec";
    const TITLE: &'static str = "Exec in Pod";
    const DESCRIPTION: &'static str = "Runs a command in a pod's container, non-interactively \
        (no shell unless you run one), and returns its stdout, stderr and exit code, each stream \
        at most 64 KiB, Secret values masked. Agents: asks the user every time; never on a \
        prod context or in a protected namespace.";
    const SIDE_EFFECT: SideEffect = SideEffect::External;
    type Input = ExecInput;
    type Output = ExecOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: ExecInput,
    ) -> BoxFuture<'static, Result<ExecOutput, ActionError>> {
        run!({
            if input.command.is_empty() || input.command[0].trim().is_empty() {
                return Err(ActionError::invalid_input("name the command to run"));
            }
            let timeout = duration(
                input.timeout.as_deref(),
                "timeout",
                EXEC_TIMEOUT,
                EXEC_TIMEOUT_MAX,
            )?;
            let conn = open(&cx, &input.on.context).await?;
            let ns = input.on.namespace(&conn).to_owned();
            let named = Named::parse(&input.name)?;
            let picked = pods::pick(&conn, &ns, &named).await?;
            let pod = picked.name();
            let container = pods::container(&picked.pod, input.container.as_deref())?;
            let values = exec::secret_values(&conn, &ns, &picked.pod).await;
            let ran = exec::run(
                &conn,
                &ns,
                exec::Call {
                    pod: &pod,
                    container: &container,
                    command: &input.command,
                    stdin: input.stdin.as_deref(),
                    timeout,
                    max: EXEC_MAX,
                },
            )
            .await?;
            let (exit_code, timed_out) = match ran.ending {
                Ending::Exited(code) => (Some(code), false),
                Ending::TimedOut => (None, true),
                Ending::Failed(message) => {
                    return Err(ActionError::failed(format!(
                        "the command didn't run in pod {pod} (container {container}): {}",
                        crate::text::one_line(&message, 500)
                    )));
                }
            };
            let (stdout, a) = crate::mask::mask_text(&ran.stdout, &values);
            let (stderr, b) = crate::mask::mask_text(&ran.stderr, &values);
            Ok(ExecOutput {
                context: conn.info.name.clone(),
                namespace: ns,
                pod,
                container,
                command: crate::mask::command_line(&crate::mask::redact_command(&input.command)),
                exit_code,
                stdout,
                stderr,
                truncated: ran.truncated,
                timed_out,
                masked: a + b,
            })
        })
    }
}

// ------------------------------------------------------------- port forward

pub use capstan_api::{ForwardInput, ForwardOutput};

/// The pod port behind `port` of `picked` (a Service's port, mapped to
/// its target port), the port asked for, and the URL scheme the ports'
/// names, appProtocol and numbers suggest ([`forward::scheme`]).
fn ports(
    picked: &pods::Picked,
    named: &Named,
    port: Option<u16>,
) -> Result<(u16, u16, Option<&'static str>), ActionError> {
    let declared = |name: Option<&str>| -> Vec<(String, u16)> {
        pods::containers(&picked.pod)
            .iter()
            .flat_map(|c| {
                c.get("ports")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
            })
            .filter_map(|p| {
                let number = u16::try_from(p.get("containerPort")?.as_u64()?).ok()?;
                let n = p.get("name").and_then(Value::as_str).unwrap_or_default();
                name.is_none_or(|want| want == n)
                    .then(|| (n.to_owned(), number))
            })
            .collect()
    };
    let Some(service) = &picked.service else {
        let port = match port {
            Some(p) => p,
            None => declared(None).first().map(|(_, p)| *p).ok_or_else(|| {
                ActionError::invalid_input(format!(
                    "{} declares no container port: name the port",
                    named.label()
                ))
            })?,
        };
        let names: Vec<String> = declared(None)
            .into_iter()
            .filter(|(_, p)| *p == port)
            .map(|(n, _)| n)
            .collect();
        let hints: Vec<&str> = names.iter().map(String::as_str).collect();
        return Ok((port, port, forward::scheme(&hints, &[port])));
    };
    let service_ports: Vec<&Value> = service
        .pointer("/spec/ports")
        .and_then(Value::as_array)
        .map(|p| p.iter().collect())
        .unwrap_or_default();
    let number = |p: &Value| {
        p.get("port")
            .and_then(Value::as_u64)
            .and_then(|n| u16::try_from(n).ok())
    };
    let chosen = match port {
        Some(want) => service_ports.iter().find(|p| number(p) == Some(want)),
        None => service_ports.first(),
    }
    .ok_or_else(|| {
        let have: Vec<String> = service_ports
            .iter()
            .filter_map(|p| number(p))
            .map(|n| n.to_string())
            .collect();
        ActionError::invalid_input(format!(
            "{} has no port {}: it has {}",
            named.label(),
            port.map(|p| p.to_string()).unwrap_or_default(),
            if have.is_empty() {
                "none".to_owned()
            } else {
                have.join(", ")
            }
        ))
    })?;
    let service_port = number(chosen).unwrap_or_default();
    let pod_port = match chosen.get("targetPort") {
        Some(Value::Number(n)) => n.as_u64().and_then(|n| u16::try_from(n).ok()),
        Some(Value::String(name)) => match name.parse::<u16>() {
            Ok(n) => Some(n),
            Err(_) => declared(Some(name)).first().map(|(_, p)| *p),
        },
        _ => Some(service_port),
    }
    .ok_or_else(|| {
        ActionError::failed(format!(
            "{}'s port {service_port} targets a port pod {} doesn't declare",
            named.label(),
            picked.name()
        ))
    })?;
    let mut hints: Vec<String> = ["name", "appProtocol"]
        .iter()
        .filter_map(|k| chosen.get(*k).and_then(Value::as_str).map(str::to_owned))
        .collect();
    hints.extend(
        declared(None)
            .into_iter()
            .filter(|(_, p)| *p == pod_port)
            .map(|(n, _)| n),
    );
    let hints: Vec<&str> = hints.iter().map(String::as_str).collect();
    let scheme = forward::scheme(&hints, &[service_port, pod_port]);
    Ok((service_port, pod_port, scheme))
}

#[derive(Debug)]
pub struct PortForward;

impl Action for PortForward {
    const ID: &'static str = "port.forward";
    const TITLE: &'static str = "Forward Port";
    const DESCRIPTION: &'static str = "Forwards a local port on 127.0.0.1 to a pod, a Service \
        (`svc/api`) or a workload, and returns its address (and `url`: `http://` when the port \
        looks like HTTP, else `tcp://`); it keeps running (in the daemon) until \
        `port.stop`, its pod goes away, or 30 minutes without a connection. Agents: asks the \
        user (on prod, every time); never in a protected namespace.";
    const SIDE_EFFECT: SideEffect = SideEffect::External;
    type Input = ForwardInput;
    type Output = ForwardOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: ForwardInput,
    ) -> BoxFuture<'static, Result<ForwardOutput, ActionError>> {
        run!({
            let idle = duration(
                input.idle_timeout.as_deref(),
                "idle_timeout",
                forward::DEFAULT_IDLE,
                forward::MAX_IDLE,
            )?;
            let forwards = cx.service::<Forwards>()?;
            let conn = open(&cx, &input.on.context).await?;
            let ns = input.on.namespace(&conn).to_owned();
            let named = Named::parse(&input.name)?;
            let picked = pods::pick(&conn, &ns, &named).await?;
            let (port, pod_port, scheme) = ports(&picked, &named, input.port)?;
            let store = cx.service::<crate::ConfigStore>()?;
            let file = store.load().map_err(|e| e.to_string());
            let prod = crate::actions::context_row(&conn.info, &file).prod;
            let plan = Plan {
                context: conn.info.name.clone(),
                namespace: ns,
                target: named.label(),
                port,
                pod: picked.name(),
                pod_port,
                scheme,
                local_port: input.local_port.unwrap_or(0),
                prod,
                started_by: if cx.caller().acts_for_user() {
                    "you".to_owned()
                } else {
                    caller_label(cx.caller())
                },
                owner: (!cx.caller().acts_for_user()).then(|| cx.caller().clone()),
                idle,
            };
            let (forward, reused) = match forwards.find(&plan) {
                Some(running) => (running, true),
                None => (forwards.start(conn, plan).await?, false),
            };
            let note = format!(
                "{} forwards to {} port {} (pod {} port {}) until `port.stop` (id {}), the pod \
                 goes away, or {} without a connection.",
                forward.shown(),
                forward.target,
                forward.port,
                forward.pod,
                forward.pod_port,
                forward.id,
                forward::words(Duration::from_secs(forward.idle_timeout_secs)),
            );
            Ok(ForwardOutput {
                forward,
                reused,
                note,
            })
        })
    }
}

pub use capstan_api::{PortListInput, PortListOutput};

#[derive(Debug)]
pub struct PortList;

impl Action for PortList {
    const ID: &'static str = "port.list";
    const TITLE: &'static str = "List Port Forwards";
    const DESCRIPTION: &'static str = "Lists the running port forwards (id, context, target, \
        local URL, connections), for people, agents and other apps.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = PortListInput;
    type Output = PortListOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: PortListInput,
    ) -> BoxFuture<'static, Result<PortListOutput, ActionError>> {
        run!({
            let forwards = cx.service::<Forwards>()?;
            let (mut running, mut stopped) = forwards.list();
            if let Some(context) = &input.context {
                running.retain(|f| &f.context == context);
                stopped.retain(|f| &f.context == context);
            }
            if !input.stopped {
                stopped.clear();
            }
            Ok(PortListOutput {
                forwards: running,
                stopped,
            })
        })
    }
}

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct PortStopInput {
    /// The forward (`port.list` shows ids).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Every forward instead.
    #[serde(default)]
    pub all: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct PortStopOutput {
    pub stopped: Vec<ForwardInfo>,
}

#[derive(Debug)]
pub struct PortStop;

impl Action for PortStop {
    const ID: &'static str = "port.stop";
    const TITLE: &'static str = "Stop Port Forward";
    const DESCRIPTION: &'static str = "Stops a port forward by id (or `all`), closing its local \
        port.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = PortStopInput;
    type Output = PortStopOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: PortStopInput,
    ) -> BoxFuture<'static, Result<PortStopOutput, ActionError>> {
        run!({
            let forwards: Arc<Forwards> = cx.service::<Forwards>()?;
            let why = if cx.caller().acts_for_user() {
                "stopped by you".to_owned()
            } else {
                format!("stopped by {}", caller_label(cx.caller()))
            };
            // An agent's call allowed because it stops only its own
            // forwards (`builtin:port-stop`) stops only its own, even if
            // someone else's started since the call was checked.
            let own_only = !cx.caller().acts_for_user()
                && match cx.policy_check() {
                    windlass_core::action::TargetCheck::Resolved(t) => {
                        t.get::<crate::policy::KubeTarget>().is_some_and(|t| t.own)
                    }
                    _ => false,
                };
            let stopped = match (&input.id, input.all) {
                (_, true) if own_only => forwards
                    .owned(None, true)
                    .into_iter()
                    .filter(|(_, owner)| owner.as_ref() == Some(cx.caller()))
                    .filter_map(|(f, _)| forwards.stop(&f.id, &why))
                    .collect(),
                (_, true) => forwards.stop_all(&why),
                (Some(id), false)
                    if own_only
                        && forwards
                            .owned(Some(id), false)
                            .first()
                            .is_some_and(|(_, owner)| owner.as_ref() != Some(cx.caller())) =>
                {
                    return Err(ActionError::denied(format!(
                        "port forward {id} isn't one you started: ask again to be asked"
                    )));
                }
                (Some(id), false) => vec![forwards.stop(id, &why).ok_or_else(|| {
                    ActionError::not_found(format!(
                        "no port forward {id} is running (`port.list` shows them)"
                    ))
                })?],
                (None, false) => {
                    return Err(ActionError::invalid_input(
                        "give the forward's `id`, or `all`",
                    ));
                }
            };
            Ok(PortStopOutput { stopped })
        })
    }
}
