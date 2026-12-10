//! Non-interactive OS Keychain credential lookup for multi-forge and tracker tokens.
//!
//! Never triggers interactive OS unlock dialogs (guarded by
//! [`crate::harness::login_keychain::refusal`]) and never persists or transmits secrets.

use crate::engine::process::{build_capture_command, run_bounded_capped};
use std::path::Path;
use std::time::Duration;
use zeroize::Zeroizing;

const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SECRET_BYTES: usize = 8192;

pub(crate) fn validate_keychain_field(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 256 || value.chars().any(|c| c.is_control() || c == '\0') {
        return Err("Invalid keychain field".to_string());
    }
    Ok(())
}

pub(crate) fn validate_keychain_secret(value: &str) -> Result<&str, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SECRET_BYTES {
        return Err("Invalid keychain secret length".to_string());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c == '\0' || c == '\r' || c == '\n')
    {
        return Err("Keychain secret contains disallowed control characters".to_string());
    }
    Ok(trimmed)
}

/// Attempts a non-interactive read from the OS Keychain for `(service, account)`.
/// Returns `Ok(None)` when absent or unavailable on the current platform.
pub(crate) fn load_non_interactive(
    service: &str,
    account: &str,
) -> Result<Option<Zeroizing<String>>, String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;

    #[cfg(target_os = "macos")]
    {
        use crate::secitem::{GenericPasswords, SecItems};
        if crate::harness::login_keychain::refusal().is_some() {
            return Ok(None);
        }
        if let Ok(Some(bytes)) = SecItems.read(service, account) {
            let secret = String::from_utf8(bytes)
                .map_err(|_| "Stored token is not valid UTF-8".to_string())?;
            let trimmed = secret.trim_end_matches(['\r', '\n']).to_string();
            if !trimmed.is_empty() {
                return Ok(Some(Zeroizing::new(trimmed)));
            }
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Ok(None);
        }
        let cmd = build_capture_command(
            sec,
            &["find-generic-password", "-s", service, "-a", account, "-w"],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "security", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES)
            .map_err(|e| format!("Keychain read failed: {}", e.into_message()))?;
        if !out.success {
            return Ok(None);
        }
        let secret = String::from_utf8(out.stdout)
            .map_err(|_| "Stored token is not valid UTF-8".to_string())?;
        let trimmed = secret.trim_end_matches(['\r', '\n']).to_string();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Zeroizing::new(trimmed)))
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Ok(None);
        };
        let _ = Path::new(&tool);
        let cmd = build_capture_command(
            &tool,
            &["lookup", "service", service, "account", account],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "secret-tool", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES)
            .map_err(|e| format!("Secret service read failed: {}", e.into_message()))?;
        if !out.success {
            return Ok(None);
        }
        let secret = String::from_utf8(out.stdout)
            .map_err(|_| "Stored token is not valid UTF-8".to_string())?;
        let trimmed = secret.trim_end_matches(['\r', '\n']).to_string();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Zeroizing::new(trimmed)))
        }
    }

    #[cfg(not(unix))]
    {
        let _ = (
            KEYCHAIN_TIMEOUT,
            MAX_SECRET_BYTES,
            build_capture_command,
            run_bounded_capped,
            Path::new(""),
        );
        Ok(None)
    }
}

/// Stores a secret in the OS Keychain for `(service, account)` without exposing the secret
/// on command-line arguments.
pub(crate) fn save_non_interactive(
    service: &str,
    account: &str,
    secret: &str,
) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    let clean_secret = validate_keychain_secret(secret)?;

    #[cfg(target_os = "macos")]
    {
        use crate::secitem::{GenericPasswords, SecItems};
        if let Some(reason) = crate::harness::login_keychain::refusal() {
            return Err(format!("OS Keychain is unavailable: {reason}"));
        }
        // Delete any pre-existing item (including one created by `/usr/bin/security`)
        // before adding so the stored item is owned in-process by this app.
        let _ = SecItems.delete(service, account);
        SecItems
            .add(service, account, clean_secret.as_bytes())
            .map_err(|e| format!("Keychain write failed: {e}"))
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Err(
                "OS secret service (secret-tool) is not available on this system".to_string(),
            );
        };
        let label = format!("Waylode ({service}: {account})");
        let cmd = build_capture_command(
            &tool,
            &[
                "store", "--label", &label, "service", service, "account", account,
            ],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(
            cmd,
            "secret-tool",
            KEYCHAIN_TIMEOUT,
            Some(clean_secret.as_bytes()),
            MAX_SECRET_BYTES,
        )
        .map_err(|e| format!("Secret service write failed: {}", e.into_message()))?;
        if !out.success {
            return Err(format!(
                "Secret service write failed with exit status {:?}",
                out.status_code
            ));
        }
        Ok(())
    }

    #[cfg(not(unix))]
    {
        let _ = clean_secret;
        Err("Saving tokens to the OS Keychain is not supported on this platform yet".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_keychain_fields_and_secrets() {
        assert!(validate_keychain_field("com.gitpulse.desktop.tracker.linear").is_ok());
        assert!(validate_keychain_field("").is_err());
        assert!(validate_keychain_field("bad\nfield").is_err());

        assert_eq!(
            validate_keychain_secret("  lin_api_123  ").unwrap(),
            "lin_api_123"
        );
        assert!(validate_keychain_secret("   ").is_err());
        assert!(validate_keychain_secret("bad\ntoken").is_err());
        assert!(validate_keychain_secret("bad\0token").is_err());
    }

    #[test]
    fn save_rejects_invalid_inputs_before_touching_keychain() {
        assert!(save_non_interactive("", "linear", "lin_api_123").is_err());
        assert!(
            save_non_interactive("com.gitpulse.desktop.tracker.linear", "", "lin_api_123").is_err()
        );
        assert!(
            save_non_interactive("com.gitpulse.desktop.tracker.linear", "linear", "  ").is_err()
        );
        assert!(
            save_non_interactive("com.gitpulse.desktop.tracker.linear", "linear", "bad\ntok")
                .is_err()
        );
    }
}
