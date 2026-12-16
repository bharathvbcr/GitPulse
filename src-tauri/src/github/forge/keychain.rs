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
    load_non_interactive_inner(service, account, false)
}

/// Attempts a non-interactive read from the OS Keychain for `(service, account)`,
/// returning `Err` when the platform keychain backend is unavailable or locked
/// so startup migration leaves the phase retryable instead of marking it complete.
pub(crate) fn load_non_interactive_strict(
    service: &str,
    account: &str,
) -> Result<Option<Zeroizing<String>>, String> {
    load_non_interactive_inner(service, account, true)
}

#[cfg(target_os = "macos")]
fn is_canonical_app_owned_service(service: &str) -> bool {
    service.starts_with("dev.vbcr.waylode.") && !service.starts_with("dev.vbcr.waylode.labs.")
}

fn load_non_interactive_inner(
    service: &str,
    account: &str,
    strict_backend: bool,
) -> Result<Option<Zeroizing<String>>, String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;

    #[cfg(target_os = "macos")]
    {
        use crate::secitem::GenericPasswords as _;

        if crate::harness::login_keychain::refusal().is_some() {
            return if strict_backend {
                Err("Login keychain is locked".to_string())
            } else {
                Ok(None)
            };
        }

        // Canonical app-owned items are created in-process via Security.framework
        // so they trust only Waylode. Read them in-process first; fall back to
        // `/usr/bin/security` only for non-`.app` items or legacy services.
        if is_canonical_app_owned_service(service) {
            if let Ok(Some(bytes)) = crate::secitem::SecItems.read(service, account) {
                let secret = String::from_utf8(bytes)
                    .map_err(|_| "Stored token is not valid UTF-8".to_string())?;
                let trimmed = secret.trim_end_matches(['\r', '\n']).to_string();
                return if trimmed.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(Zeroizing::new(trimmed)))
                };
            }
            if service.ends_with(".app") {
                return Ok(None);
            }
        }

        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return if strict_backend {
                Err("Keychain CLI unavailable".to_string())
            } else {
                Ok(None)
            };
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
            return if strict_backend {
                Err("Secret service tool unavailable".to_string())
            } else {
                Ok(None)
            };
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
        if strict_backend {
            Err("Non-interactive keychain backend unavailable on this platform".to_string())
        } else {
            Ok(None)
        }
    }
}

/// Non-interactively writes a secret to the OS Keychain for `(service, account)`.
///
/// On macOS, writes in-process via `Security.framework` (`SecItems::delete` +
/// `SecItems::add`) so the secret never appears in process `argv` (CWE-214) and
/// the resulting item carries an app-only access list rather than trusting
/// `/usr/bin/security`.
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
        use crate::secitem::GenericPasswords as _;

        if crate::harness::login_keychain::refusal().is_some() {
            return Err("Login keychain is locked".to_string());
        }
        // Delete + add (never update) ensures we never inherit a `/usr/bin/security`
        // access list on an existing item, and keeps the secret strictly in-process.
        crate::secitem::SecItems.delete(service, account)?;
        crate::secitem::SecItems.add(service, account, secret.as_bytes())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Err("Secret service tool unavailable".to_string());
        };
        let cmd = build_capture_command(
            &tool,
            &[
                "store", "--label", service, "service", service, "account", account,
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
            Some(secret.as_bytes()),
            4096,
        )
        .map_err(|e| format!("Secret service write failed: {}", e.into_message()))?;
        if !out.success {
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
        use crate::secitem::GenericPasswords as _;

        if crate::harness::login_keychain::refusal().is_some() {
            return Err("Login keychain is locked".to_string());
        }
        if is_canonical_app_owned_service(service) {
            return crate::secitem::SecItems.delete(service, account);
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Err("Keychain CLI unavailable".to_string());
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
        // Exit code 44 is `errSecItemNotFound` (already deleted).
        if !out.success && out.status_code != 44 {
            return Err("Keychain delete returned non-zero status".to_string());
        }
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Err("Secret service tool unavailable".to_string());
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
            return Err("Secret service delete returned non-zero status".to_string());
        }
        Ok(())
    }

    #[cfg(not(unix))]
    {
        Ok(())
    }
}
