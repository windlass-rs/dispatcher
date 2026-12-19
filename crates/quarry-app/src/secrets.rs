//! The secret store an embedded registry uses: the same as `quarry`'s
//! (keychain items `quarry:<workspace id>` / `connections/<name>`, then
//! `QUARRY_SECRET_*` variables).
//!
//! `QUARRY_SECRETS` picks it: `keychain` (default), `env` (variables only)
//! or `memory` (nothing persists; tests).
//!
//! A copy of `quarry-cli`'s `secrets` module, which lives in a binary
//! crate (docs/plans/quarry-friction.md, "From the desktop app").

use std::sync::Arc;

use quarry_core::secrets::EnvSecretStore;
use quarry_daemon::QUARRY;
use windlass_core::secrets::{MemorySecretStore, SecretStore};
use windlass_keychain::{KeychainSecretStore, secret_chain};

/// Picks the store: see the module docs.
pub const SECRETS_ENV: &str = "QUARRY_SECRETS";

/// The secret store for this process.
pub fn secret_store() -> Arc<dyn SecretStore> {
    let env: Arc<dyn SecretStore> = Arc::new(EnvSecretStore::new());
    match std::env::var(SECRETS_ENV).ok().as_deref() {
        Some("memory") => Arc::new(MemorySecretStore::new()),
        Some("env") => env,
        _ => match KeychainSecretStore::platform(QUARRY.keychain_service) {
            Ok(keychain) => Arc::new(secret_chain(Ok(keychain), env, EnvSecretStore::PREFIX)),
            Err(e) => {
                eprintln!(
                    "quarry: the OS keychain is unavailable ({e}); passwords come only from \
                     QUARRY_SECRET_* variables"
                );
                env
            }
        },
    }
}
