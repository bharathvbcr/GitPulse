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
        read_via_security(
            sec,
            &crate::harness::login_keychain::AbsenceMemo::shared(),
            service,
            account,
        )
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

/// One `security find-generic-password` read through `program`. A tracker or
/// forge token that is not saved is asked about on every lookup, so a "not
/// found" answer (exit status 44 from a complete run) is remembered in `memo`
/// for its TTL and answered without a spawn; any other failure is `None` as
/// before but is never remembered, and a found token never is.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn read_via_security(
    program: &str,
    memo: &crate::harness::login_keychain::AbsenceMemo,
    service: &str,
    account: &str,
) -> Result<Option<Zeroizing<String>>, String> {
    let now = std::time::Instant::now();
    if memo.is_absent(Path::new(program), service, account, now) {
        return Ok(None);
    }
    let cmd = build_capture_command(
        program,
        &["find-generic-password", "-s", service, "-a", account, "-w"],
        None,
        &[],
        None,
        None,
    );
    let out = run_bounded_capped(cmd, "security", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES)
        .map_err(|e| format!("Keychain read failed: {}", e.into_message()))?;
    if !out.success {
        let complete = out.incomplete.is_none() && out.stderr_incomplete.is_none();
        if complete && out.status_code == crate::harness::login_keychain::SECURITY_NOT_FOUND {
            memo.record_absent(Path::new(program), service, account, now);
        }
        return Ok(None);
    }
    let secret =
        String::from_utf8(out.stdout).map_err(|_| "Stored token is not valid UTF-8".to_string())?;
    let trimmed = secret.trim_end_matches(['\r', '\n']).to_string();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(Zeroizing::new(trimmed)))
    }
}

#[cfg(all(test, unix))]
mod security_tests {
    use super::*;
    use crate::harness::login_keychain::AbsenceMemo;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    /// A `security` stand-in that logs each call and answers from `item`.
    fn fake(dir: &Path, status_when_missing: i32) -> String {
        let program = dir.join("security");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{argv}'\n[ -f '{item}' ] && {{ cat '{item}'; exit 0; }}\nexit {status_when_missing}\n",
                argv = dir.join("argv").display(),
                item = dir.join("item").display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        program.display().to_string()
    }

    fn calls(dir: &Path) -> usize {
        std::fs::read_to_string(dir.join("argv"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    #[test]
    fn an_unsaved_token_is_asked_about_once_per_ttl() {
        let dir = tempfile::TempDir::new().unwrap();
        let program = fake(dir.path(), 44);
        let memo = AbsenceMemo::new(Duration::from_secs(300));
        for _ in 0..20 {
            assert!(read_via_security(&program, &memo, "svc", "linear")
                .unwrap()
                .is_none());
        }
        assert_eq!(calls(dir.path()), 1);
        // Another account is another item.
        assert!(read_via_security(&program, &memo, "svc", "jira")
            .unwrap()
            .is_none());
        assert_eq!(calls(dir.path()), 2);
    }

    #[test]
    fn a_failure_other_than_not_found_is_asked_again() {
        let dir = tempfile::TempDir::new().unwrap();
        let program = fake(dir.path(), 51);
        let memo = AbsenceMemo::new(Duration::from_secs(300));
        for _ in 0..3 {
            assert!(read_via_security(&program, &memo, "svc", "linear")
                .unwrap()
                .is_none());
        }
        assert_eq!(calls(dir.path()), 3);
        assert_eq!(memo.len(), 0);
    }

    #[test]
    fn a_saved_token_is_read_every_time_and_never_remembered() {
        let dir = tempfile::TempDir::new().unwrap();
        let program = fake(dir.path(), 44);
        let memo = AbsenceMemo::new(Duration::ZERO);
        assert!(read_via_security(&program, &memo, "svc", "linear")
            .unwrap()
            .is_none());
        std::fs::write(dir.path().join("item"), "tok-0123456789abcdef\n").unwrap();
        for _ in 0..2 {
            assert_eq!(
                read_via_security(&program, &memo, "svc", "linear")
                    .unwrap()
                    .map(|s| s.to_string()),
                Some("tok-0123456789abcdef".to_string())
            );
        }
        assert_eq!(calls(dir.path()), 3);
    }
}

#[cfg(all(test, unix, not(target_os = "macos")))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn load_non_interactive_reads_headless_fd_and_0600_sealed_file_and_rejects_0644() {
        let _guard = crate::test_support::env::env_serial();
        crate::headless_credentials::reset_fd_secrets_for_test();
        std::env::remove_var(crate::headless_credentials::FORGE_CREDENTIALS_FILE_ENV);
        std::env::remove_var(crate::headless_credentials::CREDENTIALS_FILE_ENV);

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
        std::env::set_var(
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

        std::env::remove_var(crate::headless_credentials::FORGE_CREDENTIALS_FILE_ENV);
        crate::headless_credentials::reset_fd_secrets_for_test();
    }
}
