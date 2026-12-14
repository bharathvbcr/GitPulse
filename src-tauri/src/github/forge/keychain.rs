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

/// Persists a BYOK credential in the OS Keychain for `(service, account)`.
///
/// Never triggers interactive unlock prompts when `login_keychain::refusal()` is active
/// and never logs or echoes the secret value.
pub(crate) fn save_non_interactive(
    service: &str,
    account: &str,
    secret: &str,
) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    let trimmed = secret.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SECRET_BYTES || trimmed.contains('\0') {
        return Err(
            "Token must be non-empty, at most 8192 bytes, and contain no NUL bytes.".into(),
        );
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(reason) = crate::harness::login_keychain::refusal() {
            return Err(format!("Keychain unavailable: {reason}"));
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Err("macOS security CLI is unavailable.".into());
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
                trimmed,
            ],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "security", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES)
            .map_err(|e| format!("Keychain write failed: {}", e.into_message()))?;
        if !out.success {
            return Err("Failed to store token in macOS Keychain.".into());
        }
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use std::io::Write;
        use std::process::Stdio;
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Err(
                "No OS secret service (`secret-tool`) found. Set the corresponding environment variable instead."
                    .into(),
            );
        };
        let mut child = std::process::Command::new(&tool)
            .args([
                "store",
                "--label=Waylode",
                "service",
                service,
                "account",
                account,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Failed to spawn secret-tool: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(trimmed.as_bytes())
                .map_err(|e| format!("Failed to write secret to secret-tool: {e}"))?;
        }
        let status = child
            .wait()
            .map_err(|e| format!("Failed waiting for secret-tool: {e}"))?;
        if !status.success() {
            return Err("Failed to store token in OS secret service.".into());
        }
        Ok(())
    }

    #[cfg(not(unix))]
    {
        let _ = (trimmed, service, account);
        Err("OS keychain storage is unavailable on this platform; set the environment variable instead.".into())
    }
}
