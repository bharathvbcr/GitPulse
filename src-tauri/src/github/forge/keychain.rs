//! Non-interactive OS Keychain credential CRUD for multi-forge and tracker tokens.
//!
//! Never triggers interactive OS unlock dialogs on macOS (guarded by
//! [`crate::harness::login_keychain::refusal`]) and never leaks secrets to CLI
//! arguments or callers that only query presence.

use super::validate_forge_token;
#[cfg(unix)]
use crate::engine::process::{build_capture_command, run_bounded_capped};
#[cfg(any(target_os = "macos", all(test, unix)))]
use crate::secitem::GenericPasswords;
#[cfg(target_os = "macos")]
use std::path::Path;
#[cfg(unix)]
use std::time::Duration;
#[cfg(any(target_os = "macos", windows, all(test, unix)))]
use zeroize::Zeroize;
use zeroize::Zeroizing;

#[cfg(unix)]
const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(unix)]
const MAX_SECRET_BYTES: usize = 8192;

pub(crate) fn validate_keychain_field(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 256 || value.chars().any(|c| c.is_control() || c == '\0') {
        return Err("Invalid keychain field".to_string());
    }
    Ok(())
}

/// Saves a validated token using delete-then-add through a [`GenericPasswords`]
/// store so newly created macOS items trust only Waylode (never inheriting an
/// existing `/usr/bin/security` ACL).
#[cfg(any(target_os = "macos", all(test, unix)))]
pub(crate) fn save_with_store(
    store: &dyn GenericPasswords,
    service: &str,
    account: &str,
    raw_secret: &str,
) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    let clean = Zeroizing::new(validate_forge_token(raw_secret)?.to_string());
    store
        .delete(service, account)
        .map_err(|e| format!("Keychain delete before save failed: {e}"))?;
    store
        .add(service, account, clean.as_bytes())
        .map_err(|e| format!("Keychain save failed: {e}"))?;
    Ok(())
}

/// Reads a secret through a [`GenericPasswords`] store, wiping the raw byte
/// buffer before returning.
#[cfg(any(target_os = "macos", all(test, unix)))]
pub(crate) fn load_with_store(
    store: &dyn GenericPasswords,
    service: &str,
    account: &str,
) -> Result<Option<Zeroizing<String>>, String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    let Some(mut bytes) = store
        .read(service, account)
        .map_err(|e| format!("Keychain read failed: {e}"))?
    else {
        return Ok(None);
    };
    let text =
        String::from_utf8(bytes.clone()).map_err(|_| "Stored token is not valid UTF-8".to_string());
    bytes.zeroize();
    let secret = Zeroizing::new(text?);
    let trimmed = secret.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(Zeroizing::new(trimmed.to_string())))
    }
}

/// Checks whether a `(service, account)` entry exists in a [`GenericPasswords`] store.
#[cfg(any(target_os = "macos", all(test, unix)))]
pub(crate) fn exists_with_store(
    store: &dyn GenericPasswords,
    service: &str,
    account: &str,
) -> Result<bool, String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    store
        .exists(service, account)
        .map_err(|e| format!("Keychain lookup failed: {e}"))
}

/// Deletes a `(service, account)` entry from a [`GenericPasswords`] store.
#[cfg(any(target_os = "macos", all(test, unix)))]
pub(crate) fn delete_with_store(
    store: &dyn GenericPasswords,
    service: &str,
    account: &str,
) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    store
        .delete(service, account)
        .map_err(|e| format!("Keychain delete failed: {e}"))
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
        if let Ok(Some(secret)) = load_with_store(&crate::secitem::SecItems, service, account) {
            return Ok(Some(secret));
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
        let secret = Zeroizing::new(
            String::from_utf8(out.stdout)
                .map_err(|_| "Stored token is not valid UTF-8".to_string())?,
        );
        let trimmed = secret.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Zeroizing::new(trimmed.to_string())))
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Ok(None);
        };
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
        let secret = Zeroizing::new(
            String::from_utf8(out.stdout)
                .map_err(|_| "Stored token is not valid UTF-8".to_string())?,
        );
        let trimmed = secret.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Zeroizing::new(trimmed.to_string())))
        }
    }

    #[cfg(windows)]
    {
        windows_cred::read(service, account)
    }

    #[cfg(all(not(unix), not(windows)))]
    {
        Ok(None)
    }
}

/// Checks whether a credential is stored in the OS Keychain for `(service, account)`
/// without returning the secret value.
pub(crate) fn exists(service: &str, account: &str) -> Result<bool, String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;

    #[cfg(target_os = "macos")]
    {
        if crate::harness::login_keychain::refusal().is_some() {
            return Ok(false);
        }
        exists_with_store(&crate::secitem::SecItems, service, account)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Ok(load_non_interactive(service, account)?.is_some())
    }

    #[cfg(windows)]
    {
        windows_cred::exists(service, account)
    }

    #[cfg(all(not(unix), not(windows)))]
    {
        Ok(false)
    }
}

/// Validates and stores a token in the OS Keychain for `(service, account)`.
pub(crate) fn save(service: &str, account: &str, raw_secret: &str) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    let secret = Zeroizing::new(validate_forge_token(raw_secret)?.to_string());

    #[cfg(target_os = "macos")]
    {
        if let Some(why) = crate::harness::login_keychain::refusal() {
            return Err(format!("Login Keychain unavailable: {why}"));
        }
        save_with_store(&crate::secitem::SecItems, service, account, secret.as_str())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let tool = crate::engine::process::find_external_tool("secret-tool").ok_or_else(|| {
            "secret-tool is required to store credentials on Linux (install libsecret-tools)."
                .to_string()
        })?;
        let label = format!("Waylode {service} ({account})");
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
            Some(secret.as_bytes()),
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

    #[cfg(windows)]
    {
        windows_cred::write(service, account, secret.as_str())
    }

    #[cfg(all(not(unix), not(windows)))]
    {
        let _ = secret;
        Err("OS credential storage is not supported on this platform".to_string())
    }
}

/// Removes a stored token from the OS Keychain for `(service, account)`.
/// Deleting a missing entry succeeds idempotently.
pub(crate) fn delete(service: &str, account: &str) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;

    #[cfg(target_os = "macos")]
    {
        if let Some(why) = crate::harness::login_keychain::refusal() {
            return Err(format!("Login Keychain unavailable: {why}"));
        }
        delete_with_store(&crate::secitem::SecItems, service, account)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let tool = crate::engine::process::find_external_tool("secret-tool").ok_or_else(|| {
            "secret-tool is required to remove credentials on Linux (install libsecret-tools)."
                .to_string()
        })?;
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
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(if stderr.is_empty() {
                "Secret service delete failed".to_string()
            } else {
                format!("Secret service delete failed: {stderr}")
            });
        }
        Ok(())
    }

    #[cfg(windows)]
    {
        windows_cred::delete(service, account)
    }

    #[cfg(all(not(unix), not(windows)))]
    {
        Err("OS credential storage is not supported on this platform".to_string())
    }
}

#[cfg(windows)]
mod windows_cred {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };
    use zeroize::{Zeroize, Zeroizing};

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn target_name(service: &str, account: &str) -> Vec<u16> {
        to_wide_null(&format!("{service}:{account}"))
    }

    struct CredGuard(*mut CREDENTIALW);

    impl Drop for CredGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `CredReadW`.
                unsafe { CredFree(self.0.cast()) };
            }
        }
    }

    pub(super) fn read(service: &str, account: &str) -> Result<Option<Zeroizing<String>>, String> {
        let target = target_name(service, account);
        let mut ptr: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `target` is null-terminated UTF-16 and `ptr` receives the allocated credential.
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) };
        if ok == 0 {
            // SAFETY: called immediately after a failed Win32 API call.
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                return Ok(None);
            }
            return Err(format!(
                "Windows Credential Manager read failed (error {err})"
            ));
        }
        let guard = CredGuard(ptr);
        // SAFETY: `guard.0` is non-null after `CredReadW` succeeded.
        let cred = unsafe { &*guard.0 };
        if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
            return Ok(None);
        }
        // SAFETY: `CredentialBlob` points to `CredentialBlobSize` valid bytes owned by `guard`.
        let mut bytes = unsafe {
            std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
                .to_vec()
        };
        let text = String::from_utf8(bytes.clone())
            .map_err(|_| "Stored token is not valid UTF-8".to_string());
        bytes.zeroize();
        let secret = Zeroizing::new(text?);
        let trimmed = secret.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Zeroizing::new(trimmed.to_string())))
        }
    }

    pub(super) fn exists(service: &str, account: &str) -> Result<bool, String> {
        let target = target_name(service, account);
        let mut ptr: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `target` is null-terminated UTF-16 and `ptr` receives the allocated credential.
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) };
        if ok == 0 {
            // SAFETY: called immediately after a failed Win32 API call.
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                return Ok(false);
            }
            return Err(format!(
                "Windows Credential Manager lookup failed (error {err})"
            ));
        }
        drop(CredGuard(ptr));
        Ok(true)
    }

    pub(super) fn write(service: &str, account: &str, secret: &str) -> Result<(), String> {
        let mut target = target_name(service, account);
        let mut user = to_wide_null(account);
        let mut blob = secret.as_bytes().to_vec();
        let blob_len = u32::try_from(blob.len())
            .map_err(|_| "Token exceeds Windows credential size limit".to_string())?;
        let cred = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            Comment: std::ptr::null_mut(),
            LastWritten: windows_sys::Win32::Foundation::FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            },
            CredentialBlobSize: blob_len,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: std::ptr::null_mut(),
            UserName: user.as_mut_ptr(),
        };
        // SAFETY: all pointers inside `cred` live for the duration of `CredWriteW`.
        let ok = unsafe { CredWriteW(&cred, 0) };
        blob.zeroize();
        if ok == 0 {
            // SAFETY: called immediately after a failed Win32 API call.
            let err = unsafe { GetLastError() };
            return Err(format!(
                "Windows Credential Manager write failed (error {err})"
            ));
        }
        Ok(())
    }

    pub(super) fn delete(service: &str, account: &str) -> Result<(), String> {
        let target = target_name(service, account);
        // SAFETY: `target` is null-terminated UTF-16.
        let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            // SAFETY: called immediately after a failed Win32 API call.
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                return Ok(());
            }
            return Err(format!(
                "Windows Credential Manager delete failed (error {err})"
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_keychain_field_rejects_empty_long_and_control_chars() {
        assert!(validate_keychain_field("com.gitpulse.desktop.forge.gitlab").is_ok());
        assert!(validate_keychain_field("").is_err());
        assert!(validate_keychain_field(&"a".repeat(257)).is_err());
        assert!(validate_keychain_field("bad\nfield").is_err());
        assert!(validate_keychain_field("bad\0field").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn save_with_store_uses_delete_then_add_and_trims_token() {
        let mem = crate::secitem::MemGenericPasswords::default();
        mem.put("com.gitpulse.desktop.forge.gitlab", "gitlab.com", "old-tok");

        save_with_store(
            &mem,
            "com.gitpulse.desktop.forge.gitlab",
            "gitlab.com",
            "  glpat-new-secret  ",
        )
        .expect("save should succeed");

        assert_eq!(
            mem.ops(),
            vec![
                "delete com.gitpulse.desktop.forge.gitlab",
                "add com.gitpulse.desktop.forge.gitlab",
            ]
        );
        assert_eq!(
            mem.get("com.gitpulse.desktop.forge.gitlab", "gitlab.com")
                .as_deref(),
            Some("glpat-new-secret")
        );
        assert!(
            exists_with_store(&mem, "com.gitpulse.desktop.forge.gitlab", "gitlab.com").unwrap()
        );
        let loaded = load_with_store(&mem, "com.gitpulse.desktop.forge.gitlab", "gitlab.com")
            .unwrap()
            .expect("saved token should load");
        assert_eq!(loaded.as_str(), "glpat-new-secret");

        delete_with_store(&mem, "com.gitpulse.desktop.forge.gitlab", "gitlab.com")
            .expect("delete should succeed");
        assert!(
            !exists_with_store(&mem, "com.gitpulse.desktop.forge.gitlab", "gitlab.com").unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn save_with_store_rejects_invalid_token_and_surfaces_store_errors() {
        let mem = crate::secitem::MemGenericPasswords::default();
        assert!(
            save_with_store(&mem, "com.gitpulse.desktop.tracker.linear", "linear", "   ",).is_err()
        );
        assert!(save_with_store(
            &mem,
            "com.gitpulse.desktop.tracker.linear",
            "linear",
            "bad\ntoken",
        )
        .is_err());
        assert!(
            mem.ops().is_empty(),
            "invalid token must fail before touching store"
        );

        mem.fail_add
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let err = save_with_store(
            &mem,
            "com.gitpulse.desktop.tracker.linear",
            "linear",
            "lin_api_valid_token",
        )
        .unwrap_err();
        assert!(err.contains("Keychain save failed"));
    }
}
