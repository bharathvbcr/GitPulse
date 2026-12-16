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

/// Non-interactively writes a secret to the OS Keychain for `(service, account)`.
pub(crate) fn store_non_interactive(
    service: &str,
    account: &str,
    secret: &str,
) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    if secret.is_empty() || secret.len() > MAX_SECRET_BYTES || secret.contains('\0') {
        return Err("Invalid keychain secret".to_string());
    }

    #[cfg(target_os = "macos")]
    {
        if crate::harness::login_keychain::refusal().is_some() {
            return Err("Login keychain is locked".to_string());
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Err("Keychain CLI unavailable".to_string());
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
                secret,
            ],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "security", KEYCHAIN_TIMEOUT, None, 4096)
            .map_err(|e| format!("Keychain write failed: {}", e.into_message()))?;
        if !out.success {
            return Err("Keychain write returned non-zero status".to_string());
        }
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use crate::procguard::LockedSpawn as _;
        use std::io::Write as _;
        use std::process::{Command, Stdio};
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Err("Secret service tool unavailable".to_string());
        };
        let mut child = Command::new(&tool)
            .args([
                "store", "--label", service, "service", service, "account", account,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn_locked()
            .map_err(|_| "Secret service spawn failed".to_string())?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(secret.as_bytes())
                .map_err(|_| "Secret service write failed".to_string())?;
        }
        let status = child
            .wait()
            .map_err(|_| "Secret service wait failed".to_string())?;
        if !status.success() {
            return Err("Secret service store returned non-zero status".to_string());
        }
        Ok(())
    }

    #[cfg(not(unix))]
    {
        let _ = secret;
        Err("Non-interactive keychain write unsupported on this platform".to_string())
    }
}

/// Non-interactively removes a legacy secret from the OS Keychain for `(service, account)`.
pub(crate) fn delete_non_interactive(service: &str, account: &str) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;

    #[cfg(target_os = "macos")]
    {
        if crate::harness::login_keychain::refusal().is_some() {
            return Err("Login keychain is locked".to_string());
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
        let _ = run_bounded_capped(cmd, "security", KEYCHAIN_TIMEOUT, None, 4096);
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
        let _ = run_bounded_capped(cmd, "secret-tool", KEYCHAIN_TIMEOUT, None, 4096);
        Ok(())
    }

    #[cfg(not(unix))]
    {
        Ok(())
    }
}
