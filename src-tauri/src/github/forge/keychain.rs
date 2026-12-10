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

/// Returns whether a non-empty token is stored in the OS Keychain for `(service, account)`,
/// without ever returning the secret bytes to the caller.
pub(crate) fn has_token(service: &str, account: &str) -> bool {
    load_non_interactive(service, account)
        .ok()
        .flatten()
        .is_some()
}

/// Stores a forge or tracker token in the OS Keychain non-interactively (never passing the
/// secret on process `argv`). Replaces any existing item for `(service, account)`.
pub(crate) fn save_non_interactive(
    service: &str,
    account: &str,
    secret: &str,
) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    let trimmed = secret.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SECRET_BYTES {
        return Err("Token length is out of bounds".to_string());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c == '\0' || c == '\r' || c == '\n')
    {
        return Err("Token contains disallowed control characters".to_string());
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(reason) = crate::harness::login_keychain::refusal() {
            return Err(reason);
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Err("macOS Keychain CLI (/usr/bin/security) is unavailable".to_string());
        }
        // Pass the command and hex-encoded secret via `security -i` stdin so the token never
        // appears in process argv or requires shell quoting.
        let mut hex_secret = String::with_capacity(trimmed.len() * 2);
        for b in trimmed.as_bytes() {
            use std::fmt::Write;
            let _ = write!(&mut hex_secret, "{b:02x}");
        }
        let escape_quoted = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            "add-generic-password -U -s \"{}\" -a \"{}\" -X \"{}\"\n",
            escape_quoted(service),
            escape_quoted(account),
            hex_secret
        );
        let cmd = build_capture_command(sec, &["-i"], None, &[], None, None);
        let out = run_bounded_capped(
            cmd,
            "security",
            KEYCHAIN_TIMEOUT,
            Some(script.as_bytes()),
            MAX_SECRET_BYTES,
        )
        .map_err(|e| format!("Keychain write failed: {}", e.into_message()))?;
        if !out.success {
            return Err("Keychain write failed".to_string());
        }
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Err(
                "secret-tool is unavailable on this system; set GITLAB_TOKEN in the environment instead."
                    .to_string(),
            );
        };
        let label = format!("Waylode ({account})");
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
            Some(trimmed.as_bytes()),
            MAX_SECRET_BYTES,
        )
        .map_err(|e| format!("Secret service write failed: {}", e.into_message()))?;
        if !out.success {
            return Err("Secret service write failed".to_string());
        }
        Ok(())
    }

    #[cfg(not(unix))]
    {
        let _ = trimmed;
        Err("OS Keychain writes are not supported on this platform; set GITLAB_TOKEN in the environment instead.".to_string())
    }
}

/// Removes a stored forge or tracker token from the OS Keychain for `(service, account)`.
/// Removing an absent item succeeds without error.
pub(crate) fn remove_non_interactive(service: &str, account: &str) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;

    #[cfg(target_os = "macos")]
    {
        if let Some(reason) = crate::harness::login_keychain::refusal() {
            return Err(reason);
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Ok(());
        }
        let cmd = build_capture_command(
            sec,
            &["delete-generic-password", "-s", service, "-a", account],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "security", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES)
            .map_err(|e| format!("Keychain remove failed: {}", e.into_message()))?;
        if !out.success {
            // Exit code 44 is errSecItemNotFound; treat missing item as already removed.
            if out.status_code == 44 {
                return Ok(());
            }
            return Err("Keychain remove failed".to_string());
        }
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Ok(());
        };
        let cmd = build_capture_command(
            &tool,
            &["clear", "service", service, "account", account],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "secret-tool", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES)
            .map_err(|e| format!("Secret service remove failed: {}", e.into_message()))?;
        if !out.success {
            return Err("Secret service remove failed".to_string());
        }
        Ok(())
    }

    #[cfg(not(unix))]
    {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_keychain_fields_and_rejects_bad_secrets() {
        assert!(validate_keychain_field("com.gitpulse.desktop.forge.gitlab").is_ok());
        assert!(validate_keychain_field("").is_err());
        assert!(validate_keychain_field("bad\nfield").is_err());
        assert!(save_non_interactive("svc", "acc", "").is_err());
        assert!(save_non_interactive("svc", "acc", "tok\nen").is_err());
    }
}
