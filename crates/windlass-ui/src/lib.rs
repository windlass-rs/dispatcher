//! Windlass app shell: the GPUI pieces every agent-ready local app shares.
//!
//! - [`ui`]: the wrapper around `gpui-component` (widgets, dialogs,
//!   notifications, the Windlass theme applied to the widgets). It is the
//!   only module of this crate that imports `gpui-component`.
//! - [`theme`]: the Windlass look: color tokens, Geist and Geist Mono
//!   (bundled, SIL OFL 1.1), the type, spacing, radius and height scale,
//!   and [`TextScale`](theme::TextScale) for text sizes.
//! - [`palette`]: the command palette, fed by the app's entries (usually one
//!   per registry action).
//! - [`approvals`]: the stack of approval cards, answering the kernel's
//!   `approval.*` actions; the app words what only it knows through an
//!   [`ApprovalPresenter`](approvals::ApprovalPresenter).
//! - [`status`]: status-bar pieces (the backend lamp, the approvals badge).
//! - [`diff`]: a unified diff, classified and drawn (approval cards,
//!   dry runs, confirm dialogs).
//! - [`grid`]: a data grid's model (columns, rows of JSON values, TSV and
//!   JSON copies); its widget is [`ui::grid`].
//! - [`connection`]: the app's handle on its backend ([`AppConnection`]):
//!   the daemon first (started with the product's CLI, replaced when
//!   outdated), else an embedded registry; switchable at runtime.
//! - [`runtime`]: the tokio side of a GPUI app ([`RuntimeBackend`] runs a
//!   backend's calls on a runtime it owns).
//! - [`top_bar`]: the top bar (wordmark, context pills, search field,
//!   approvals pill, settings button).
//! - [`settings`]: the settings frame (a nav of sections, rows, path rows),
//!   with the kernel's sections: where actions run (daemon or embedded,
//!   with the switch), the product's paths, then the app's own.
//!
//! The app reaches its backend through an [`ActionClient`].

pub mod approvals;
pub mod button;
pub mod caption;
pub mod chip;
pub mod code;
pub mod connection;
pub mod diff;
pub mod empty;
pub mod grid;
pub mod inspector;
pub mod nav;
pub mod page;
pub mod palette;
pub mod runtime;
pub mod settings;
pub mod status;
pub mod table;
pub mod theme;
pub mod top_bar;
pub mod ui;

pub use connection::AppConnection;
pub use runtime::RuntimeBackend;

use futures::future::BoxFuture;
use serde_json::Value;
use windlass_core::action::ActionError;

/// How shell views run registry actions: the app's handle on its backend
/// (a daemon connection or an embedded registry), invoking as the window's
/// own caller.
pub trait ActionClient: 'static {
    /// Runs `action` with a JSON input.
    fn invoke(&self, action: &str, input: Value) -> BoxFuture<'static, Result<Value, ActionError>>;
}
