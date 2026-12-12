//! Non-interactive OS Keychain credential lookup for multi-forge and tracker tokens.
//!
//! Never triggers interactive OS unlock dialogs (guarded by
//! [`crate::harness::login_keychain::refusal`]) and never persists or transmits secrets.
//! Platform implementations live in [`crate::host_capabilities`].

use zeroize::Zeroizing;

pub(crate) fn validate_keychain_field(value: &str) -> Result<(), String> {
    crate::host_capabilities::validate_secret_field(value)
}

/// Attempts a non-interactive read from the OS credential store for `(service, account)`.
/// Returns `Ok(None)` when absent or unavailable on the current platform.
pub(crate) fn load_non_interactive(
    service: &str,
    account: &str,
) -> Result<Option<Zeroizing<String>>, String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    crate::host_capabilities::current().read_secret(service, account)
}
