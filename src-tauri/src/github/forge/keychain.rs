//! Non-interactive credential storage for multi-forge and tracker tokens.
//!
//! Routes through [`crate::credentials::store::UnifiedSecretStore`] so macOS
//! Keychain, Windows Credential Manager, Linux Secret Service, and the
//! encrypted local vault fallback all work uniformly without interactive
//! unlock prompts.

use crate::credentials::store::{validate_secret_key, UnifiedSecretStore};
use zeroize::Zeroizing;

pub(crate) fn validate_keychain_field(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 256 || value.chars().any(|c| c.is_control() || c == '\0') {
        return Err("Invalid keychain field".to_string());
    }
    Ok(())
}

/// Attempts a non-interactive read from the unified local secret store for
/// `(service, account)`. Returns `Ok(None)` when absent.
pub(crate) fn load_non_interactive(
    service: &str,
    account: &str,
) -> Result<Option<Zeroizing<String>>, String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    validate_secret_key(service, account)?;
    let store = match UnifiedSecretStore::open_system() {
        Ok(store) => store,
        Err(_) => return Ok(None),
    };
    store.load(service, account)
}

/// Saves a forge or tracker token into the unified local secret store.
#[allow(dead_code)]
pub(crate) fn save_non_interactive(
    service: &str,
    account: &str,
    secret: &str,
) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    let store = UnifiedSecretStore::open_system()?;
    store.save(service, account, secret)
}

/// Deletes a forge or tracker token from the unified local secret store.
#[allow(dead_code)]
pub(crate) fn delete_non_interactive(service: &str, account: &str) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    let store = UnifiedSecretStore::open_system()?;
    store.delete(service, account)
}

/// Checks non-interactively whether a forge or tracker token exists.
#[allow(dead_code)]
pub(crate) fn exists_non_interactive(service: &str, account: &str) -> Result<bool, String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    let store = match UnifiedSecretStore::open_system() {
        Ok(store) => store,
        Err(_) => return Ok(false),
    };
    store.exists(service, account)
}
