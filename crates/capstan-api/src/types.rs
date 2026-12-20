//! The types other apps exchange with Capstan: `capstan-core`'s actions use
//! these very definitions (re-exported there), so the JSON Schemas Capstan
//! publishes and what callers send can't drift apart.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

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

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ForwardInput {
    #[serde(flatten)]
    pub on: On,
    /// A pod, a Service (`svc/api`: one of its running pods) or a
    /// workload (`deployment/api`).
    pub name: String,
    /// The port: a Service's own port (default: its first), or the pod's
    /// (default: its first declared container port).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// The local port on 127.0.0.1 (default: any free one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_port: Option<u16>,
    /// It stops after this long without a connection: `30m` (default),
    /// at most `24h`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ForwardOutput {
    #[serde(flatten)]
    pub forward: ForwardInfo,
    /// The same forward was already running: this is it.
    pub reused: bool,
    /// What happens next, in words.
    pub note: String,
}

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct PortListInput {
    /// Only this context's forwards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Also the recently stopped ones, and why they stopped.
    #[serde(default)]
    pub stopped: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct PortListOutput {
    /// The running forwards, oldest first.
    pub forwards: Vec<ForwardInfo>,
    /// With `stopped`: the last ones that stopped, newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stopped: Vec<ForwardInfo>,
}

/// One forward, running or stopped. The typed record other apps discover
/// through `port.list` (Dispatcher could use `url` as an environment's
/// base URL).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForwardInfo {
    /// What `port.stop` takes.
    pub id: String,
    pub context: String,
    pub namespace: String,
    /// What was asked for: `service/api`, `deployment/api`, `pod/api-7d9f`.
    pub target: String,
    /// The port asked for (a Service's own port, for a Service).
    pub port: u16,
    /// The pod the connections go to.
    pub pod: String,
    /// Its port.
    pub pod_port: u16,
    /// Always on 127.0.0.1.
    pub local_port: u16,
    /// `127.0.0.1:54321`.
    pub address: String,
    /// `http://127.0.0.1:54321` (or `https://`) when the port looks like
    /// HTTP (its name or appProtocol says so, or a well-known HTTP port),
    /// else `tcp://127.0.0.1:54321`: connect to `address`.
    pub url: String,
    /// The context is prod.
    pub prod: bool,
    /// Who started it (`Claude Code`, `you`).
    pub started_by: String,
    /// Unix milliseconds.
    pub started_ms: u64,
    /// It stops after this long without a connection.
    pub idle_timeout_secs: u64,
    /// Connections so far.
    pub connections: u64,
    /// Connections open now.
    pub active: u64,
    /// The last connection's end (or the start), Unix milliseconds.
    pub last_used_ms: u64,
    /// The last connection's error (`connection refused`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Why it stopped; absent while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_ms: Option<u64>,
}

impl ForwardInfo {
    /// `service/api on kind-dev at 127.0.0.1:54321`.
    pub fn phrase(&self) -> String {
        format!("{} on {} at {}", self.target, self.context, self.address)
    }

    /// The port looks like HTTP: `url` is an `http://` or `https://` URL a
    /// browser can open.
    pub fn is_http(&self) -> bool {
        self.url.starts_with("http://") || self.url.starts_with("https://")
    }

    /// What to show for it: the URL for HTTP, else the address.
    pub fn shown(&self) -> &str {
        if self.is_http() {
            &self.url
        } else {
            &self.address
        }
    }
}
