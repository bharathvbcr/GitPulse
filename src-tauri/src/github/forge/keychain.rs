// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! OS credential store access for multi-forge and tracker tokens.
//!
//! Lookups are non-interactive: they never trigger OS unlock dialogs (guarded by
//! [`crate::harness::login_keychain::refusal`]). [`save`] and [`delete`] run only
//! when the person asks for them in Settings.
//!
//! On macOS a token saved here is an item the app makes in-process (see
//! [`crate::secitem`]), under the service name lookups already use and an account
//! starting with `waylode:`. The item a person made with
//! `/usr/bin/security` sits under the plain account and stays readable. The two
//! must not share a name: asking for an item the other program made raises a
//! Keychain prompt. On Linux both go through `secret-tool`, the token on stdin.

use crate::engine::process::{build_capture_command, run_bounded_capped};
use std::path::Path;
use std::time::Duration;
use zeroize::Zeroizing;

const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SECRET_BYTES: usize = 8192;
/// Long enough for a person to answer the keyring's own unlock prompt.
#[cfg(unix)]
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);
/// Marks the account of an item the app made itself.
#[cfg(any(target_os = "macos", all(test, unix)))]
const APP_ACCOUNT_PREFIX: &str = "waylode:";

#[cfg(any(target_os = "macos", all(test, unix)))]
fn app_account(account: &str) -> String {
    format!("{APP_ACCOUNT_PREFIX}{account}")
}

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
        let app_items: Option<&dyn crate::secitem::GenericPasswords> =
            if crate::harness::claude_key::is_desktop_app() {
                Some(&crate::secitem::SecItems)
            } else {
                None
            };
        read_app_item_first(
            app_items,
            sec,
            &crate::harness::absence_memo::AbsenceMemo::shared(),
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

/// The app's own item when there is one, else the item made with `security`.
/// `app_items` is `None` in a process other than the app, which the app's item
/// would answer with a prompt. The app's item is asked for before the absence
/// memo, so a token saved right after a failed lookup is found at once.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn read_app_item_first(
    app_items: Option<&dyn crate::secitem::GenericPasswords>,
    program: &str,
    memo: &crate::harness::absence_memo::AbsenceMemo,
    service: &str,
    account: &str,
) -> Result<Option<Zeroizing<String>>, String> {
    if let Some(items) = app_items {
        if let Some(bytes) = items.read(service, &app_account(account))? {
            return String::from_utf8(bytes)
                .map(|secret| Some(Zeroizing::new(secret)))
                .map_err(|_| "Stored token is not valid UTF-8".to_string());
        }
    }
    read_via_security(program, memo, service, account)
}

/// Whether a token for `(service, account)` is in the store.
pub(super) fn is_saved(service: &str, account: &str) -> Result<bool, String> {
    // Decided from the item's attributes, so the app's own item is not decrypted.
    #[cfg(target_os = "macos")]
    if write_refusal().is_none() {
        use crate::secitem::GenericPasswords;
        if crate::secitem::SecItems.exists(service, &app_account(account))? {
            return Ok(true);
        }
    }
    Ok(load_non_interactive(service, account)?.is_some())
}

/// Why a token can't be saved or removed on this machine, or `None` when it can.
pub(super) fn write_refusal() -> Option<String> {
    if crate::cred_broker::is_configured() {
        return Some(
            "Tokens come from a credential broker here, which Waylode can only read.".to_string(),
        );
    }
    #[cfg(target_os = "macos")]
    {
        crate::harness::login_keychain::refusal()
            .map(|why| format!("Waylode can't use the login Keychain: {why}"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        crate::engine::process::find_external_tool("secret-tool")
            .is_none()
            .then(|| {
                "Saving a token needs secret-tool. Install it (the libsecret-tools package on Debian and Ubuntu)."
                    .to_string()
            })
    }
    #[cfg(not(unix))]
    {
        Some("Waylode can't save a token on Windows yet.".to_string())
    }
}

/// Refuses a write that the store could not make, or that a provisioned
/// read-only source would hide.
fn check_writable(service: &str, account: &str) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    if let Some(why) = write_refusal() {
        return Err(why);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    if crate::headless_credentials::read_forge_token(service, account)?.is_some() {
        return Err(
            "This token comes from a provisioned credential source, which Waylode can only read."
                .to_string(),
        );
    }
    Ok(())
}

/// Saves `token` for `(service, account)`, replacing the one saved before in a
/// single step, so a refused save leaves the earlier token in place. Confirmed by
/// reading it back.
pub(super) fn save(service: &str, account: &str, token: &str) -> Result<(), String> {
    check_writable(service, account)?;
    #[cfg(target_os = "macos")]
    crate::secitem::SecItems
        .upsert(service, &app_account(account), token.as_bytes())
        .map_err(|e| format!("Couldn't save the token in the Keychain: {e}"))?;
    #[cfg(all(unix, not(target_os = "macos")))]
    store_via_secret_tool(&secret_tool()?, service, account, token)?;
    match load_non_interactive(service, account)? {
        Some(stored) if stored.as_str() == token => Ok(()),
        _ => Err("The credential store didn't keep the token.".to_string()),
    }
}

/// Removes the token for `(service, account)`, including one made by hand with
/// `security` under the same name: a lookup would otherwise go on finding it.
pub(super) fn delete(service: &str, account: &str) -> Result<(), String> {
    check_writable(service, account)?;
    #[cfg(target_os = "macos")]
    {
        use crate::secitem::GenericPasswords;
        crate::secitem::SecItems
            .delete(service, &app_account(account))
            .map_err(|e| format!("Couldn't remove the token from the Keychain: {e}"))?;
        delete_via_security("/usr/bin/security", service, account)?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    clear_via_secret_tool(&secret_tool()?, service, account)?;
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn secret_tool() -> Result<String, String> {
    crate::engine::process::find_external_tool("secret-tool")
        .ok_or_else(|| "secret-tool isn't installed.".to_string())
}

/// The token goes in on stdin: a process's arguments are readable by every other
/// process of this user.
#[cfg(all(unix, not(target_os = "macos")))]
fn store_via_secret_tool(
    tool: &str,
    service: &str,
    account: &str,
    token: &str,
) -> Result<(), String> {
    let label = format!("Waylode token for {account}");
    let cmd = build_capture_command(
        tool,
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
        WRITE_TIMEOUT,
        Some(token.as_bytes()),
        MAX_SECRET_BYTES,
    )
    .map_err(|e| format!("Couldn't save the token: {}", e.into_message()))?;
    if out.success {
        return Ok(());
    }
    Err(match first_line(&out.stderr) {
        Some(why) => format!("The keyring refused the token: {why}"),
        None => "The keyring refused the token.".to_string(),
    })
}

#[cfg(all(unix, not(target_os = "macos")))]
fn clear_via_secret_tool(tool: &str, service: &str, account: &str) -> Result<(), String> {
    let cmd = build_capture_command(
        tool,
        &["clear", "service", service, "account", account],
        None,
        &[],
        None,
        None,
    );
    let out = run_bounded_capped(cmd, "secret-tool", WRITE_TIMEOUT, None, MAX_SECRET_BYTES)
        .map_err(|e| format!("Couldn't remove the token: {}", e.into_message()))?;
    // `clear` also fails, without a word, when there was nothing to remove.
    match first_line(&out.stderr) {
        Some(why) if !out.success => Err(format!("The keyring kept the token: {why}")),
        _ => Ok(()),
    }
}

/// The first line a tool wrote to stderr, short enough for a message.
#[cfg(all(unix, not(target_os = "macos")))]
fn first_line(stderr: &[u8]) -> Option<String> {
    String::from_utf8_lossy(stderr)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(200).collect())
}

/// Removes the item made with `security`; one that is not there is removed already.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn delete_via_security(program: &str, service: &str, account: &str) -> Result<(), String> {
    let cmd = build_capture_command(
        program,
        &["delete-generic-password", "-s", service, "-a", account],
        None,
        &[],
        None,
        None,
    );
    // The answer lists the item's attributes, never its secret.
    let out = run_bounded_capped(cmd, "security", WRITE_TIMEOUT, None, MAX_SECRET_BYTES)
        .map_err(|e| format!("Couldn't remove the token: {}", e.into_message()))?;
    if out.success || out.status_code == crate::harness::absence_memo::SECURITY_NOT_FOUND {
        Ok(())
    } else {
        Err(format!(
            "Couldn't remove the token from the Keychain (security exited with status {}).",
            out.status_code
        ))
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
    memo: &crate::harness::absence_memo::AbsenceMemo,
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
        if complete && out.status_code == crate::harness::absence_memo::SECURITY_NOT_FOUND {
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
    use crate::harness::absence_memo::AbsenceMemo;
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

    #[test]
    fn a_token_the_app_saved_after_a_failed_lookup_is_found_without_asking_security() {
        let dir = tempfile::TempDir::new().unwrap();
        let program = fake(dir.path(), 44);
        let memo = AbsenceMemo::new(Duration::from_secs(300));
        let items = crate::secitem::MemGenericPasswords::default();
        let read = |app: bool| {
            let items: Option<&dyn crate::secitem::GenericPasswords> =
                if app { Some(&items) } else { None };
            read_app_item_first(items, &program, &memo, "svc", "linear").unwrap()
        };
        assert!(read(true).is_none());
        assert_eq!(calls(dir.path()), 1);

        // The absence `security` just reported is still remembered here.
        let token = concat!("saved-by", "-the-app");
        items.put("svc", "waylode:linear", token);
        assert!(read(true).is_some_and(|found| found.as_str() == token));
        assert_eq!(calls(dir.path()), 1);
        // Another process would be answered with a prompt, so it never asks.
        assert!(read(false).is_none());
        assert_eq!(items.ops().len(), 2);
    }

    #[test]
    fn an_item_made_with_security_is_still_read_when_the_app_has_none() {
        let dir = tempfile::TempDir::new().unwrap();
        let program = fake(dir.path(), 44);
        let token = concat!("made-by", "-hand");
        std::fs::write(dir.path().join("item"), token).unwrap();
        let memo = AbsenceMemo::new(Duration::from_secs(300));
        let items = crate::secitem::MemGenericPasswords::default();
        let found = read_app_item_first(Some(&items), &program, &memo, "svc", "linear").unwrap();
        assert!(found.is_some_and(|found| found.as_str() == token));
    }

    #[test]
    fn removing_an_item_security_does_not_have_succeeds_and_a_refusal_does_not() {
        let dir = tempfile::TempDir::new().unwrap();
        let absent = fake(dir.path(), 44);
        assert_eq!(delete_via_security(&absent, "svc", "linear"), Ok(()));
        let refused = fake(dir.path(), 51);
        assert!(delete_via_security(&refused, "svc", "linear").is_err());
        let argv = std::fs::read_to_string(dir.path().join("argv")).unwrap();
        assert_eq!(
            argv.lines().next(),
            Some("delete-generic-password -s svc -a linear")
        );
    }
}

#[cfg(all(test, unix, not(target_os = "macos")))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A `secret-tool` stand-in that keeps its arguments and stdin, then exits
    /// with `status` after writing `stderr`.
    fn fake_secret_tool(dir: &Path, status: i32, stderr: &str) -> String {
        let program = dir.join("secret-tool");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{argv}'\ncat > '{stdin}'\nprintf '%s' '{stderr}' >&2\nexit {status}\n",
                argv = dir.join("argv").display(),
                stdin = dir.join("stdin").display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        program.display().to_string()
    }

    #[test]
    fn a_token_reaches_secret_tool_on_stdin_and_never_in_its_arguments() {
        let dir = tempfile::TempDir::new().unwrap();
        let tool = fake_secret_tool(dir.path(), 0, "");
        let token = concat!("not-a-real", "-token");
        store_via_secret_tool(&tool, "svc", "gitlab.com", token).unwrap();
        let argv = std::fs::read_to_string(dir.path().join("argv")).unwrap();
        assert!(!argv.contains(token));
        assert!(argv.ends_with("service\nsvc\naccount\ngitlab.com\n"));
        let stdin = std::fs::read_to_string(dir.path().join("stdin")).unwrap();
        assert!(stdin == token);
    }

    #[test]
    fn a_keyring_refusal_is_reported_and_clearing_nothing_is_not_one() {
        let dir = tempfile::TempDir::new().unwrap();
        let tool = fake_secret_tool(dir.path(), 1, "Cannot autolaunch D-Bus");
        let token = concat!("not-a-real", "-token");
        let refused = store_via_secret_tool(&tool, "svc", "linear", token);
        assert!(refused.is_err_and(|why| why.ends_with("token: Cannot autolaunch D-Bus")));
        assert_eq!(
            clear_via_secret_tool(&tool, "svc", "linear"),
            Err("The keyring kept the token: Cannot autolaunch D-Bus".to_string())
        );
        let quiet = fake_secret_tool(dir.path(), 1, "");
        assert_eq!(clear_via_secret_tool(&quiet, "svc", "linear"), Ok(()));
        let argv = std::fs::read_to_string(dir.path().join("argv")).unwrap();
        assert_eq!(argv, "clear\nservice\nsvc\naccount\nlinear\n");
    }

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
