//! Capstan's contract for other Windlass apps (ARCHITECTURE.md §2b, "App
//! mesh"; `docs/plans/capstan.md`, "Mesh integrations").
//!
//! Dispatcher and Quarry reach cluster services through Capstan's port
//! forwards. They call Capstan's daemon over the app mesh with typed inputs
//! and outputs, and need neither its handlers nor its Kubernetes client:
//!
//! - **Types** (always): the inputs and outputs of `context.list`,
//!   `port.list` and `port.forward`, which `capstan-core` uses as its own
//!   (one definition, so they can't drift), and [`ServiceRef`], how a file
//!   of another app names a cluster service (`{ capstan = "svc/api",
//!   context = "kind-dev", namespace = "shop", port = 8080 }`) with its
//!   stable [identity](ServiceRef::identity)
//!   (`capstan://kind-dev/shop/service/api:8080`).
//! - **Calls** (feature `client`): the [`RemoteAction`] markers
//!   ([`client::PortForward`], [`client::PortList`],
//!   [`client::ContextList`]) and [`client::forward`] /
//!   [`client::context`] over a [`Link`] to Capstan.
//!
//! [`RemoteAction`]: https://docs.rs/windlass-protocol
//! [`Link`]: https://docs.rs/windlass-protocol

mod service;
mod types;

#[cfg(feature = "client")]
pub mod client;

pub use service::{SCHEME, ServiceRef, ServiceRefError, target_label};
pub use types::{
    ContextListInput, ContextListOutput, ContextRow, ForwardInfo, ForwardInput, ForwardOutput, On,
    PortListInput, PortListOutput,
};

/// Capstan's app name on the mesh (`AppIdentity::name`).
pub const APP: &str = "capstan";
