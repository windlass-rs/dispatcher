//! The [`Forwarder`] the host installs: forwards from Capstan's daemon over
//! the app mesh (ARCHITECTURE.md §5, "Forwards"; §2b, "App mesh").
//!
//! Calls run in Capstan as `app:dispatcher` (from the Dispatcher daemon,
//! the mesh's verified app) or `other:dispatcher` (an embedded host, which
//! isn't): Capstan's policy and approvals decide, and nothing about
//! Dispatcher's own caller is passed on. The user's own sends may use a
//! forward that runs (`port.list`, a read); anyone else's asks Capstan for
//! one every time (`port.forward`), so a forward the user opened is no
//! shortcut past Capstan's approval for an agent.

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use capstan_api::client::{self as capstan, Reuse};
use dispatcher_core::action::ActionError;
use dispatcher_core::forward::{Forward, Forwarder, ServiceRef};
use futures::future::{BoxFuture, FutureExt};
use windlass_protocol::mesh::Link;

/// Forwards from Capstan, through a cached [`Link`] to its daemon.
pub struct CapstanForwarder {
    link: Arc<Link>,
}

impl fmt::Debug for CapstanForwarder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CapstanForwarder")
            .field("link", &self.link)
            .finish()
    }
}

impl CapstanForwarder {
    /// Capstan in the windlass home's mesh, or in `mesh_dir` (tests).
    pub fn new(mesh_dir: Option<PathBuf>) -> Self {
        let mut link = capstan::link(&dispatcher_protocol::DISPATCHER);
        if let Some(dir) = mesh_dir {
            link = link.in_dir(dir);
        }
        Self {
            link: Arc::new(link),
        }
    }
}

impl Forwarder for CapstanForwarder {
    fn forward(
        &self,
        service: &ServiceRef,
        for_user: bool,
    ) -> BoxFuture<'static, Result<Forward, ActionError>> {
        let link = Arc::clone(&self.link);
        let service = service.clone();
        async move {
            let reuse = if for_user { Reuse::Running } else { Reuse::Ask };
            let what = format!("sending to {}", service.identity());
            let info = capstan::forward(&link, &service, reuse)
                .await
                .map_err(|e| capstan::into_action_error(e, &what))?;
            // Capstan binds loopback only. Anything else isn't a forward
            // this send's approvals and secret bindings were about.
            let local = info
                .address
                .parse::<SocketAddr>()
                .ok()
                .filter(|a| a.ip().is_loopback())
                .ok_or_else(|| {
                    ActionError::failed(format!(
                        "Capstan's forward to {} listens on {:?}, not on this computer's \
                         loopback: refusing to send there",
                        service.identity(),
                        info.address
                    ))
                })?;
            Ok(Forward {
                id: info.id,
                address: local.to_string(),
                prod: info.prod,
            })
        }
        .boxed()
    }
}
