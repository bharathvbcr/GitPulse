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

pub(crate) fn validate_keychain_secret(secret: &str) -> Result<&str, String> {
    let trimmed = secret.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SECRET_BYTES {
        return Err("Token must be non-empty and within 8192 bytes".to_string());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c == '\0' || c == '\r' || c == '\n')
    {
        return Err("Token contains disallowed control characters".to_string());
    }
    Ok(trimmed)
}

/// Returns true when non-interactive OS Keychain storage is available on this platform.
pub(crate) fn is_keychain_supported() -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::harness::login_keychain::refusal().is_none()
            && Path::new("/usr/bin/security").is_file()
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        crate::engine::process::find_external_tool("secret-tool").is_some()
    }

    #[cfg(not(unix))]
    {
        false
    }
}

/// Checks whether a non-empty token exists in the OS Keychain for `(service, account)`
/// without returning the secret value.
pub(crate) fn has_token(service: &str, account: &str) -> Result<bool, String> {
    Ok(load_non_interactive(service, account)?.is_some())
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
        if crate::harness::login_keychain::refusal().is_some() {
            return Ok(None);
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

/// Stores or replaces a secret in the OS Keychain non-interactively.
///
/// Uses macOS `security add-generic-password -U` and Linux `secret-tool store` (reading
/// the secret from stdin). Never logs secret values and refuses when the login keychain
/// is locked or unavailable.
pub(crate) fn store_non_interactive(
    service: &str,
    account: &str,
    secret: &str,
) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    let clean = validate_keychain_secret(secret)?;

    #[cfg(target_os = "macos")]
    {
        if crate::harness::login_keychain::refusal().is_some() {
            return Err(
                "OS Keychain is locked or unavailable in this session; set the environment variable instead."
                    .to_string(),
            );
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Err("macOS security CLI is not available on this system.".to_string());
        }
        let cmd = build_capture_command(
            sec,
            &[
                "add-generic-password",
                "-U",
                "-s",
                service,
                "-a",
                account,
                "-w",
                clean,
            ],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "security", KEYCHAIN_TIMEOUT, None, 4096)
            .map_err(|e| format!("Keychain save failed: {}", e.into_message()))?;
        if !out.success {
            return Err("Failed to store token in macOS Keychain.".to_string());
        }
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Err(
                "No OS secret service (`secret-tool`) found; set the environment variable instead."
                    .to_string(),
            );
        };
        let label = format!("Waylode forge token ({account})");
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
            Some(clean.as_bytes()),
            4096,
        )
        .map_err(|e| format!("Secret service save failed: {}", e.into_message()))?;
        if !out.success {
            return Err("Failed to store token in OS secret service.".to_string());
        }
        Ok(())
    }

    #[cfg(not(unix))]
    {
        let _ = clean;
        Err("OS Keychain storage is not supported on this platform; set the environment variable instead.".to_string())
    }
}

/// Deletes a stored secret from the OS Keychain non-interactively.
/// Succeeds idempotently when the entry is already absent.
pub(crate) fn delete_non_interactive(service: &str, account: &str) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;

    #[cfg(target_os = "macos")]
    {
        if crate::harness::login_keychain::refusal().is_some() {
            return Err("OS Keychain is locked or unavailable in this session.".to_string());
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Err("macOS security CLI is not available on this system.".to_string());
        }
        let cmd = build_capture_command(
            sec,
            &["delete-generic-password", "-s", service, "-a", account],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "security", KEYCHAIN_TIMEOUT, None, 4096)
            .map_err(|e| format!("Keychain delete failed: {}", e.into_message()))?;
        if !out.success {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if stderr.contains("could not be found") {
                return Ok(());
            }
            return Err("Failed to delete token from macOS Keychain.".to_string());
        }
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Err("No OS secret service (`secret-tool`) found.".to_string());
        };
        let cmd = build_capture_command(
            &tool,
            &["clear", "service", service, "account", account],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "secret-tool", KEYCHAIN_TIMEOUT, None, 4096)
            .map_err(|e| format!("Secret service delete failed: {}", e.into_message()))?;
        if !out.success {
            return Err("Failed to delete token from OS secret service.".to_string());
        }
        Ok(())
    }

    #[cfg(not(unix))]
    {
        Err("OS Keychain storage is not supported on this platform.".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_keychain_fields_and_secrets() {
        assert!(validate_keychain_field("com.gitpulse.desktop.forge.gitlab").is_ok());
        assert!(validate_keychain_field("").is_err());
        assert!(validate_keychain_field("bad\nfield").is_err());
        assert!(validate_keychain_field("bad\0field").is_err());

        assert_eq!(
            validate_keychain_secret("  glpat-abc123  ").unwrap(),
            "glpat-abc123"
        );
        assert!(validate_keychain_secret("   ").is_err());
        assert!(validate_keychain_secret("tok\nen").is_err());
        assert!(validate_keychain_secret(&"a".repeat(MAX_SECRET_BYTES + 1)).is_err());
    }
}
