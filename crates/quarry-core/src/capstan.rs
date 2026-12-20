//! Connections through a Capstan port forward (`via` in a connection file;
//! ARCHITECTURE.md §2b "App mesh", docs/plans/capstan.md "Mesh
//! integrations"):
//!
//! ```toml
//! engine = "postgres"
//! database = "app"
//! user = "app"
//! via = { capstan = "svc/postgres", context = "kind-dev", namespace = "shop", port = 5432 }
//! ```
//!
//! - **Connecting.** Quarry asks Capstan's daemon, over the app mesh, for a
//!   forward to the service and connects to its local port. The user's own
//!   calls may use a forward that already runs (`port.list`); an agent's
//!   asks Capstan for one every time (`port.forward`), so Capstan's policy
//!   decides whether this caller of Quarry reaches the cluster.
//! - **Prod.** The connection is prod when its Capstan context is (one tag
//!   governs both apps): [`ConnectionTrust::apply`](crate::trust::ConnectionTrust::apply)
//!   adds `prod` from Capstan's answer to `context.list`, asked before every
//!   agent call is decided ([`CapstanMesh::refresh`]). When Capstan can't
//!   say (not running, an unknown context), the connection counts as prod.
//! - **Errors.** Every error from Capstan carries `details.mesh`:
//!   `{ "app": "capstan", "state": ... }`, the state `not_running`,
//!   `unreachable`, `denied` (Capstan's policy or its user refused the
//!   forward) or `failed` (anything else Capstan answered), so a client can
//!   word it and offer a retry ([`from_capstan`]).
//! - **Trust.** The password is bound to the service, not to the forward's
//!   local port ([`crate::trust::connection_fingerprint`]).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Mutex, PoisonError};

use capstan_api::client::{self as capstan, Reuse};
use serde_json::{Value, json};
use windlass_core::action::{ActionError, ErrorCode};
use windlass_protocol::mesh::Link;

use crate::workspace::ServiceRef;

/// Capstan, for connections with `via`: a cached [`Link`] to its daemon and
/// what it said about each context.
#[derive(Debug)]
pub struct CapstanMesh {
    link: Link,
    /// Context name → prod, as Capstan last said.
    prod: Mutex<HashMap<String, bool>>,
}

/// A forward a connection goes through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forwarded {
    /// Capstan's forward id.
    pub id: String,
    /// Where it listens (always loopback).
    pub address: SocketAddr,
    /// Capstan counts the context as prod.
    pub prod: bool,
}

impl CapstanMesh {
    /// Over `link` (`capstan_api::client::link(&QUARRY)` in Quarry's
    /// processes).
    pub fn new(link: Link) -> Self {
        Self {
            link,
            prod: Mutex::new(HashMap::new()),
        }
    }

    fn remember(&self, context: &str, prod: bool) {
        self.prod
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(context.to_owned(), prod);
    }

    /// Whether `context` is prod, as Capstan last said; `None` when it
    /// hasn't been asked (or couldn't say).
    pub fn cached(&self, context: &str) -> Option<bool> {
        self.prod
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(context)
            .copied()
    }

    /// Asks Capstan whether `context` is prod (`context.list`) and
    /// remembers it. `None`: Capstan didn't say (not running, or no such
    /// context), and what was remembered is forgotten, so the connection
    /// counts as prod.
    pub async fn refresh(&self, context: &str) -> Option<bool> {
        match capstan::context(&self.link, context).await {
            Ok(Some(row)) => {
                self.remember(context, row.prod);
                Some(row.prod)
            }
            _ => {
                self.prod
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(context);
                None
            }
        }
    }

    /// A forward to `service`, for `connection`: a running one for the
    /// user's own calls (`for_user`), else always through Capstan's
    /// `port.forward` and its policy.
    pub async fn forward(
        &self,
        connection: &str,
        service: &ServiceRef,
        for_user: bool,
    ) -> Result<Forwarded, ActionError> {
        service.check().map_err(|e| {
            ActionError::invalid_input(format!("connections/{connection}.toml: via: {e}"))
        })?;
        let reuse = if for_user { Reuse::Running } else { Reuse::Ask };
        let what = format!("connection {connection:?} (via {})", service.identity());
        let info = capstan::forward(&self.link, service, reuse)
            .await
            .map_err(|e| from_capstan(capstan::into_action_error(e, &what)))?;
        self.remember(&service.context, info.prod);
        // Capstan binds loopback only: anything else isn't the forward the
        // call's approvals and the password's binding were about.
        let address = info
            .address
            .parse::<SocketAddr>()
            .ok()
            .filter(|a| a.ip().is_loopback())
            .ok_or_else(|| {
                ActionError::failed(format!(
                    "Capstan's forward for {what} listens on {:?}, not on this computer's \
                     loopback: refusing to connect there",
                    info.address
                ))
            })?;
        Ok(Forwarded {
            id: info.id,
            address,
            prod: info.prod,
        })
    }
}

/// An error Capstan answered (or Capstan not answering), marked as Capstan's:
/// `details.mesh` is `{ "app": "capstan", "state": ... }` (see the module
/// docs). `not_running` and `unreachable` come marked from `capstan-api`;
/// Capstan's own answers become `denied` or `failed`, and their details
/// (an approval id, its outcome) stay.
pub fn from_capstan(mut error: ActionError) -> ActionError {
    let mut details = match error.details.take() {
        Some(Value::Object(map)) => map,
        Some(other) => {
            let mut map = serde_json::Map::new();
            map.insert("capstan".into(), other);
            map
        }
        None => serde_json::Map::new(),
    };
    if !details.contains_key("mesh") {
        let state = if error.code == ErrorCode::Denied {
            "denied"
        } else {
            "failed"
        };
        details.insert(
            "mesh".into(),
            json!({ "app": capstan_api::APP, "state": state }),
        );
    }
    error.details = Some(Value::Object(details));
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capstan_errors_are_marked() {
        let denied = from_capstan(
            ActionError::denied("Capstan: the user denied port.forward")
                .with_details(json!({ "approval_id": "a1", "outcome": "deny" })),
        );
        assert_eq!(
            denied.details,
            Some(json!({
                "approval_id": "a1",
                "outcome": "deny",
                "mesh": { "app": "capstan", "state": "denied" },
            }))
        );
        let failed = from_capstan(ActionError::not_found("Capstan: no such Service"));
        assert_eq!(
            failed.details,
            Some(json!({ "mesh": { "app": "capstan", "state": "failed" } }))
        );
        let not_running = ActionError::failed("needs Capstan")
            .with_details(json!({ "mesh": { "app": "capstan", "state": "not_running" } }));
        assert_eq!(
            from_capstan(not_running.clone()).details,
            not_running.details
        );
    }
}
