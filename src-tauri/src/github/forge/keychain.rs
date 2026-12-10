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

#[cfg(any(target_os = "macos", test))]
fn format_macos_security_store_stdin(service: &str, account: &str, secret: &str) -> String {
    fn escape_arg(value: &str) -> String {
        let mut out = String::with_capacity(value.len() + 2);
        out.push('"');
        for ch in value.chars() {
            if matches!(ch, '"' | '\\') {
                out.push('\\');
            }
            out.push(ch);
        }
        out.push('"');
        out
    }

    let mut hex = String::with_capacity(secret.len() * 2);
    for byte in secret.as_bytes() {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!(
        "add-generic-password -U -s {} -a {} -X {}\n",
        escape_arg(service),
        escape_arg(account),
        hex
    )
}

/// Stores a secret in the OS Keychain for `(service, account)` without interactive dialogs
/// and without placing the secret in process argv.
pub(crate) fn store_non_interactive(
    service: &str,
    account: &str,
    secret: &str,
) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    let clean = super::validate_forge_token(secret)?;

    #[cfg(target_os = "macos")]
    {
        if crate::harness::login_keychain::refusal().is_some() {
            return Err(
                "OS Keychain is locked or unavailable for non-interactive writes".to_string(),
            );
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Err("macOS security CLI is unavailable".to_string());
        }
        let script = Zeroizing::new(format_macos_security_store_stdin(service, account, clean));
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
            return Err("Keychain write failed (login keychain may be locked)".to_string());
        }
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Err(
                "secret-tool is not installed; install libsecret-tools or set GITLAB_TOKEN"
                    .to_string(),
            );
        };
        let label = format!("Waylode Forge ({account})");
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
        let _ = clean;
        Err(
            "OS Keychain writes are not supported on this platform; set GITLAB_TOKEN in your environment."
                .to_string(),
        )
    }
}

/// Deletes a stored secret from the OS Keychain for `(service, account)` without interactive dialogs.
/// Treating an already-absent entry as success keeps removal idempotent.
pub(crate) fn delete_non_interactive(service: &str, account: &str) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;

    #[cfg(target_os = "macos")]
    {
        if crate::harness::login_keychain::refusal().is_some() {
            return Err(
                "OS Keychain is locked or unavailable for non-interactive deletes".to_string(),
            );
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Err("macOS security CLI is unavailable".to_string());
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
            .map_err(|e| format!("Keychain delete failed: {}", e.into_message()))?;
        // Exit code 44 is errSecItemNotFound; deleting an absent entry is idempotent.
        if !out.success && out.exit_code != Some(44) {
            return Err("Keychain delete failed".to_string());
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
            .map_err(|e| format!("Secret service delete failed: {}", e.into_message()))?;
        if !out.success {
            return Err("Secret service delete failed".to_string());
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
    fn validates_keychain_fields_and_rejects_control_chars() {
        assert!(validate_keychain_field("com.gitpulse.desktop.forge.gitlab").is_ok());
        assert!(validate_keychain_field("").is_err());
        assert!(validate_keychain_field("bad\nfield").is_err());
        assert!(validate_keychain_field("bad\0field").is_err());
    }

    #[test]
    fn formats_macos_store_stdin_with_hex_secret() {
        let line = format_macos_security_store_stdin(
            "com.gitpulse.desktop.forge.gitlab",
            "git.corp.example",
            "glpat-abc\"123",
        );
        assert!(line.starts_with(
            "add-generic-password -U -s \"com.gitpulse.desktop.forge.gitlab\" -a \"git.corp.example\" -X "
        ));
        assert!(!line.contains("glpat-abc"));
        assert!(line.ends_with('\n'));
    }

    #[test]
    fn store_rejects_empty_or_control_tokens_before_invoking_os_tool() {
        assert!(store_non_interactive("svc", "gitlab.com", "").is_err());
        assert!(store_non_interactive("svc", "gitlab.com", "bad\ntoken").is_err());
        assert!(store_non_interactive("", "gitlab.com", "glpat-valid").is_err());
    }
}
