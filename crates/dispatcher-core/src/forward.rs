//! Cluster services reached through Capstan's port forwards (ARCHITECTURE.md
//! §5, "Forwards"): an environment's `[forwards]` table names services, and
//! `request.send` gets a forward to the one a URL begins with from a
//! [`Forwarder`], a service the host installs (`dispatcher-host` asks
//! Capstan's daemon over the app mesh). Core only knows the trait: no
//! protocol, no runtime.

use std::fmt;
use std::sync::Arc;

use futures::future::BoxFuture;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::action::ActionError;
pub use crate::model::ServiceRef;

/// A running port forward to a service, on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Forward {
    /// Capstan's id for it (`capstan forwards` lists them).
    pub id: String,
    /// Where it listens: `127.0.0.1:54321`.
    pub address: String,
    /// Capstan counts the service's context as prod.
    pub prod: bool,
}

/// Gets forwards to services. A registry service, as
/// `Arc<dyn Forwarder>`; without one, a send to a `[forwards]` service
/// fails saying so.
pub trait Forwarder: Send + Sync + fmt::Debug {
    /// A forward to `service`. `for_user`: the send is the user's own
    /// (their app or CLI), which may use a forward that already runs;
    /// anyone else's (an agent's, an MCP client's) asks Capstan for the
    /// forward every time, so Capstan's own policy decides whether this
    /// caller of Dispatcher gets one, even when the user opened it.
    fn forward(
        &self,
        service: &ServiceRef,
        for_user: bool,
    ) -> BoxFuture<'static, Result<Forward, ActionError>>;
}

/// The registry service: the installed [`Forwarder`].
pub type Forwarders = Arc<dyn Forwarder>;
