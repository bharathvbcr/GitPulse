//! Non-interactive OS secret store credential lookup for multi-forge and tracker tokens.
//!
//! Routes through the shared cross-platform [`crate::secitem`] store (macOS
//! `Security.framework`, Windows Credential Manager, Linux Secret Service).
//! Never triggers interactive OS unlock dialogs and never persists or transmits secrets.

use crate::secitem::{GenericPasswords, SecretStoreUnavailable};
use zeroize::{Zeroize, Zeroizing};

pub(crate) fn validate_keychain_field(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 256 || value.chars().any(|c| c.is_control() || c == '\0') {
        return Err("Invalid keychain field".to_string());
    }
    Ok(())
}

/// Structured outcome of a non-interactive forge/tracker credential lookup.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ForgeKeychainLookup {
    Found(Zeroizing<String>),
    NotFound,
    Unavailable(SecretStoreUnavailable),
}

/// Attempts a non-interactive read from the shared OS secret store for `(service, account)`,
/// returning a structured unavailable status when no OS keyring daemon is active.
pub(crate) fn load_non_interactive_status(
    service: &str,
    account: &str,
) -> Result<ForgeKeychainLookup, String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;

    let store = match crate::secitem::system_store() {
        Ok(store) => store,
        Err(unavailable) => return Ok(ForgeKeychainLookup::Unavailable(unavailable)),
    };
    match load_non_interactive_from(store.as_ref(), service, account)? {
        Some(secret) => Ok(ForgeKeychainLookup::Found(secret)),
        None => Ok(ForgeKeychainLookup::NotFound),
    }
}

/// Reads and trims a secret from a specific [`GenericPasswords`] store.
pub(crate) fn load_non_interactive_from(
    store: &dyn GenericPasswords,
    service: &str,
    account: &str,
) -> Result<Option<Zeroizing<String>>, String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;

    let Some(mut raw_bytes) = store.read(service, account)? else {
        return Ok(None);
    };
    let secret = String::from_utf8(raw_bytes.clone());
    raw_bytes.zeroize();
    let secret = secret.map_err(|_| "Stored token is not valid UTF-8".to_string())?;
    let trimmed = secret.trim_end_matches(['\r', '\n']).to_string();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(Zeroizing::new(trimmed)))
    }
}

/// Attempts a non-interactive read from the OS secret store for `(service, account)`.
/// Returns `Ok(None)` when absent or when no OS keyring daemon is active.
pub(crate) fn load_non_interactive(
    service: &str,
    account: &str,
) -> Result<Option<Zeroizing<String>>, String> {
    match load_non_interactive_status(service, account)? {
        ForgeKeychainLookup::Found(secret) => Ok(Some(secret)),
        ForgeKeychainLookup::NotFound | ForgeKeychainLookup::Unavailable(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secitem::MemGenericPasswords;

    #[test]
    fn load_non_interactive_from_reads_and_trims_secret_via_shared_store() {
        let store = MemGenericPasswords::default();
        assert_eq!(
            load_non_interactive_from(&store, "waylode.gitlab", "token"),
            Ok(None)
        );
        store.put("waylode.gitlab", "token", "test-forge-token-fixture\n");
        let loaded = load_non_interactive_from(&store, "waylode.gitlab", "token")
            .unwrap()
            .expect("stored token must be returned");
        assert_eq!(loaded.as_str(), "test-forge-token-fixture");
    }

    #[test]
    fn load_non_interactive_rejects_invalid_fields() {
        let store = MemGenericPasswords::default();
        assert!(load_non_interactive_from(&store, "", "account").is_err());
        assert!(load_non_interactive_from(&store, "service", "bad\naccount").is_err());
    }
}
