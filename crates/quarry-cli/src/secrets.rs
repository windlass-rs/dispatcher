//! The secret store `quarry` uses: the kernel's keychain and environment
//! stores, with Quarry's names (items `quarry:<workspace id>` /
//! `connections/<name>`, variables `QUARRY_SECRET_*`).
//!
//! `QUARRY_SECRETS` picks the store: `keychain` (default; then
//! `QUARRY_SECRET_*` variables), `env` (variables only) or `memory`
//! (nothing persists; tests). The kernel's
//! `windlass_keychain::product_secret_store` does the picking, through
//! [`quarry_daemon::secret_store`], which the desktop app uses too.

pub use quarry_daemon::secret_store;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::Arc;

    use keyring_core::Entry;
    use quarry_daemon::QUARRY;
    use windlass_core::secrets::{Secret, SecretKey, SecretStore as _};
    use windlass_keychain::KeychainSecretStore;

    /// Passwords stay where earlier builds put them.
    #[test]
    fn keychain_items_keep_their_names() {
        let mock: Arc<keyring_core::CredentialStore> = keyring_core::mock::Store::new().unwrap();
        let store = KeychainSecretStore::with_store(QUARRY.keychain_service, Arc::clone(&mock));
        let key = SecretKey::new("ws-1", "connections", "app");
        store.set(&key, &Secret::new("pw")).unwrap();
        let item = Entry::new_in_store(&mock, "quarry:ws-1", "connections/app").unwrap();
        assert_eq!(item.get_password().unwrap(), "pw");
    }
}
