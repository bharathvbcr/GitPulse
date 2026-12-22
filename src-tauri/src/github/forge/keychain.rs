// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

    #[cfg(unix)]
    if crate::cred_broker::is_configured() {
        if !crate::cred_broker::is_authorized_reader() {
            return Err("Forge token broker access is not authorized for this binary".to_string());
        }
        let Some(secret) = crate::cred_broker::fetch_forge_token(service, account)? else {
            return Ok(None);
        };
        let trimmed = secret.trim_end_matches(['\r', '\n']).to_string();
        return if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Zeroizing::new(trimmed)))
        };
    }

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
        if let Some(secret) = crate::headless_credentials::read_forge_token(service, account)? {
            return Ok(Some(secret));
        }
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

#[cfg(all(test, unix, not(target_os = "macos")))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn load_non_interactive_reads_headless_fd_and_0600_sealed_file_and_rejects_0644() {
        let serial = crate::test_support::env::env_serial();
        crate::headless_credentials::reset_fd_secrets_for_test();
        let _unset = crate::test_support::env::bind_env(&serial)
            .remove(crate::headless_credentials::FORGE_CREDENTIALS_FILE_ENV)
            .remove(crate::headless_credentials::CREDENTIALS_FILE_ENV);

        // 1. FD-backed forge token works without secret-tool.
        crate::headless_credentials::seed_fd_secrets_for_test(&[(
            "dev.vbcr.waylode.forge:github",
            "tok-fd-forge-secret-012345",
        )]);
        assert_eq!(
            load_non_interactive("dev.vbcr.waylode.forge", "github")
                .unwrap()
                .map(|s| s.to_string()),
            Some("tok-fd-forge-secret-012345".to_string())
        );

        // 2. Sealed 0600 file works without secret-tool.
        crate::headless_credentials::reset_fd_secrets_for_test();
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("forge.json");
        std::fs::write(
            &path,
            r#"{"dev.vbcr.waylode.forge:gitlab":"tok-sealed-forge-secret-67890"}"#,
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let _env = crate::test_support::env::bind_env(&serial).set(
            crate::headless_credentials::FORGE_CREDENTIALS_FILE_ENV,
            &path,
        );
        assert_eq!(
            load_non_interactive("dev.vbcr.waylode.forge", "gitlab")
                .unwrap()
                .map(|s| s.to_string()),
            Some("tok-sealed-forge-secret-67890".to_string())
        );

        // 3. World-readable 0644 file fails closed.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_non_interactive("dev.vbcr.waylode.forge", "gitlab").is_err());

        crate::headless_credentials::reset_fd_secrets_for_test();
    }
}
