//! Capstan: the Kubernetes console a coding agent can't hurt prod with,
//! on the Windlass kernel (`docs/plans/capstan.md`).
//!
//! Every call names its cluster context. Reads are free, changes show a
//! diff and ask, prod asks every time, and Secret values never reach the
//! model.
//!
//! - [`CAPSTAN`] and [`Capstan`]: who the app is, to the daemon, the CLI
//!   and MCP ([`AppIdentity`]), and to the registry ([`Product`]).
//! - [`clusters`]: the user's kubeconfig and a client per context.
//! - [`config`]: `capstan.toml`, the user's prod tags and protected
//!   namespaces, bound to where each context points.
//! - [`actions`]: `context.*`, `resource.*`, `log.read`, `event.list`,
//!   `workload.*`, `rollout.undo`; [`pod_actions`]: `pod.exec` and
//!   `port.forward`, `port.list`, `port.stop`.
//! - [`forward`]: the running port forwards, which keep the daemon busy.
//! - [`policy`]: who may run what without asking, as rule data.
//! - [`mask`]: Secret values, masked for every caller.
//! - [`registry`]: everything assembled; the CLI, the daemon and the tests
//!   start here.
//!
//! No workspace: Capstan's state is the kubeconfig plus `capstan.toml`,
//! both the user's, so calls name a context rather than a directory, and
//! there are no known roots to approve.

pub mod actions;
pub mod clusters;
pub mod config;
pub mod diff;
pub mod exec;
#[cfg(feature = "fake-api")]
pub mod fake;
pub mod forward;
pub mod kinds;
pub mod manifest;
pub mod mask;
pub mod ops;
pub mod pod_actions;
pub mod pods;
pub mod policy;
pub mod table;

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use windlass_core::Product;
use windlass_core::action::{AuditSink, BackgroundWork, RegistryError, register_approval_actions};
use windlass_core::policy::register_policy_actions;
use windlass_protocol::AppIdentity;

pub use clusters::{Clusters, ContextInfo};
pub use config::ConfigStore;

/// Capstan's names and paths: socket `capstan.sock` in the `capstan`
/// directory, `CAPSTAN_*` variables, MCP server `capstan`. A release build
/// is one compiled with `CAPSTAN_RELEASE_BUILD=1` (no release flow yet).
pub const CAPSTAN: AppIdentity =
    AppIdentity::new("capstan", "Capstan", "CAPSTAN", env!("CARGO_PKG_VERSION"))
        .with_socket_file("capstan.sock")
        .with_release_build_env(option_env!("CAPSTAN_RELEASE_BUILD"));

/// The product marker the registry and broker are generic over.
#[derive(Debug)]
pub enum Capstan {}

impl Product for Capstan {
    // No events of its own yet: the kernel's (actions, jobs, approvals).
    type Event = windlass_core::events::Event;
    windlass_core::cli_product_texts!(program: "capstan", env_prefix: "CAPSTAN");

    /// A manifest's Secret values are masked in approvals and the audit log.
    fn redact_input(action: &str, input: &Value) -> Value {
        mask::redact_input(action, input)
    }
}

pub type Registry = windlass_core::action::Registry<Capstan>;
pub type RegistryBuilder = windlass_core::action::RegistryBuilder<Capstan>;
pub type ApprovalBroker = windlass_core::action::ApprovalBroker<Capstan>;
pub type Event = windlass_core::events::Event;

/// `capstan.toml`: `$CAPSTAN_CONFIG`, else `<config dir>/capstan/capstan.toml`.
pub fn config_path() -> Option<PathBuf> {
    CAPSTAN.config_file("CONFIG", "capstan.toml")
}

/// What [`registry`] is built from.
pub struct Options {
    /// The kubeconfig.
    pub clusters: Arc<Clusters>,
    /// capstan.toml.
    pub config: ConfigStore,
    /// The user's own rules (`policy.toml`), checked before the built-in ones.
    pub policy_file: Option<PathBuf>,
    pub audit: Option<Arc<dyn AuditSink>>,
    /// Interactive in the daemon; `no_responder` in-process (an agent's
    /// "ask" is denied at once, saying how to start the daemon).
    pub broker: ApprovalBroker,
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Options")
            .field("clusters", &self.clusters)
            .field("config", &self.config)
            .field("policy_file", &self.policy_file)
            .finish_non_exhaustive()
    }
}

/// The app: its actions, policy (and `policy.rules`, `policy.test`),
/// audit and approvals.
pub fn registry(options: Options) -> Result<Arc<Registry>, RegistryError> {
    let mut builder = Registry::builder()
        .policy(policy::policy(options.policy_file))
        .approvals(options.broker)
        .service(options.config);
    builder.insert_service_arc(options.clusters);
    // Port forwards run in this process; in the daemon they keep it busy.
    let forwards = Arc::new(forward::Forwards::default());
    let busy = Arc::clone(&forwards);
    builder = builder.service(BackgroundWork::new(move || busy.busy()));
    builder.insert_service_arc(forwards);
    if let Some(audit) = options.audit {
        builder = builder.shared_audit(audit);
    }
    actions::register(&mut builder)?;
    register_approval_actions(&mut builder)?;
    register_policy_actions::<_, policy::CapstanRule>(&mut builder)?;
    Ok(builder.build())
}

/// Text helpers.
pub(crate) mod text {
    /// `text` on one line, at most `max` characters.
    pub fn one_line(text: &str, max: usize) -> String {
        let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
        windlass_core::text::sanitize(&flat, max)
    }
}
