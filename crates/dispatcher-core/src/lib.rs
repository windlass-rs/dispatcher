//! Workspace model, action registry and events. No UI, no HTTP client.

pub mod action;
pub mod actions;
pub mod convert;
pub mod error;
pub mod events;
pub mod expect;
pub mod forward;
pub mod id;
pub mod interpolate;
pub mod mask;
pub mod model;
pub mod network;
pub mod policy;
pub mod secrets;
pub mod session;
pub mod state;
pub mod store;
pub mod transport;
pub mod workspace;

pub use windlass_core::{entitlements, toml_merge};

pub use error::{MethodError, RequestIdError, StoreError, WorkspaceError};
pub use id::{FOLDER_FILE, RequestId};
pub use interpolate::{
    ForwardPlacement, Layer, PrepareError, Scope, ScopeError, SecretDestination, SecretUse,
    Segment, TemplateError, VarLayers, prepare, prepare_with_secret_uses,
};
pub use model::{
    Body, CookieSource, Environment, FORMAT_VERSION, Folder, KeyValue, LocalConfig, Manifest,
    Method, NetworkSettings, Request, RequestSettings, SecretSpec, SendMode, ServiceRef,
};
pub use secrets::{
    CallerSecretEnv, ChainSecretStore, EnvSecretStore, MemorySecretStore, Secret, SecretError,
    SecretKey, SecretStore,
};
pub use store::{FsStore, WorkspaceStore};
pub use workspace::{
    Diagnostic, NewWorkspace, Revision, Severity, TreeNode, Workspace, find_root, run_order,
};
