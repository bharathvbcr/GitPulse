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
        return Err("Token must be non-empty and within the 8 KiB keychain limit".to_string());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c == '\0' || c == '\r' || c == '\n')
    {
        return Err("Token contains disallowed control characters".to_string());
    }
    Ok(trimmed)
}

#[cfg(any(target_os = "macos", test))]
fn format_macos_security_add_command(
    service: &str,
    account: &str,
    secret: &str,
) -> Result<String, String> {
    // Reject quotes, backslashes, or whitespace in service/account so the
    // `security -i` stdin line is unambiguously parsed without shell escaping.
    for field in [service, account] {
        if field
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | ';') || c.is_control())
        {
            return Err("Keychain service/account contains disallowed characters".to_string());
        }
    }
    let mut hex = String::with_capacity(secret.len() * 2);
    for b in secret.as_bytes() {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(format!(
        "add-generic-password -U -s {service} -a {account} -X {hex}\n"
    ))
}

/// Attempts a non-interactive write to the OS Keychain for `(service, account)`.
///
/// Secrets are passed via `stdin` rather than command-line arguments so they
/// never appear in process listings (`ps`). Returns `Err` when keychain access
/// is unavailable or refused so the caller can surface actionable feedback.
pub(crate) fn store_non_interactive(
    service: &str,
    account: &str,
    secret: &str,
) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    let clean_secret = validate_keychain_secret(secret)?;

    #[cfg(target_os = "macos")]
    {
        if let Some(reason) = crate::harness::login_keychain::refusal() {
            return Err(format!("Login Keychain unavailable: {reason}"));
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Err("macOS security CLI not found at /usr/bin/security".to_string());
        }
        let stdin_cmd = Zeroizing::new(format_macos_security_add_command(
            service,
            account,
            clean_secret,
        )?);
        let cmd = build_capture_command(sec, &["-i"], None, &[], None, None);
        let out = run_bounded_capped(
            cmd,
            "security",
            KEYCHAIN_TIMEOUT,
            Some(stdin_cmd.as_bytes()),
            MAX_SECRET_BYTES,
        )
        .map_err(|e| format!("Keychain write failed: {}", e.into_message()))?;
        if !out.success {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(if stderr.is_empty() {
                "Keychain write failed".to_string()
            } else {
                format!("Keychain write failed: {stderr}")
            });
        }
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Err(
                "No OS secret service tool (`secret-tool`) found; set the provider environment variable instead."
                    .to_string(),
            );
        };
        let cmd = build_capture_command(
            &tool,
            &[
                "store",
                "--label=Waylode tracker token",
                "service",
                service,
                "account",
                account,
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
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(if stderr.is_empty() {
                "Secret service write failed".to_string()
            } else {
                format!("Secret service write failed: {stderr}")
            });
        }
        Ok(())
    }

    #[cfg(not(unix))]
    {
        let _ = (
            clean_secret,
            KEYCHAIN_TIMEOUT,
            MAX_SECRET_BYTES,
            build_capture_command,
            run_bounded_capped,
            Path::new(""),
        );
        Err(
            "OS Keychain writes are not supported on this platform; set the provider environment variable instead."
                .to_string(),
        )
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_keychain_secret_rejects_empty_control_and_oversized() {
        assert!(validate_keychain_secret("").is_err());
        assert!(validate_keychain_secret("   ").is_err());
        assert!(validate_keychain_secret("tok\nen").is_err());
        assert!(validate_keychain_secret("tok\0en").is_err());
        assert!(validate_keychain_secret(&"a".repeat(MAX_SECRET_BYTES + 1)).is_err());
        assert_eq!(
            validate_keychain_secret("  lin_api_test  ").unwrap(),
            "lin_api_test"
        );
    }

    #[test]
    fn format_macos_security_add_command_hex_encodes_secret_and_blocks_injection() {
        let cmd = format_macos_security_add_command(
            "com.gitpulse.desktop.tracker.linear",
            "linear",
            "ab:12",
        )
        .unwrap();
        assert_eq!(
            cmd,
            "add-generic-password -U -s com.gitpulse.desktop.tracker.linear -a linear -X 61623a3132\n"
        );
        assert!(format_macos_security_add_command("svc bad", "acct", "tok").is_err());
        assert!(format_macos_security_add_command("svc", "acct\"inject", "tok").is_err());
    }
}
