//! Unified local secret store across macOS, Windows, and Linux with an
//! encrypted local vault fallback when no OS keyring daemon is available.
//!
//! Backends:
//! - **macOS**: in-process `Security.framework` ([`crate::secitem::SecItems`]),
//!   falling back to [`LocalVault`] if the login Keychain is unavailable.
//! - **Windows**: Windows Credential Manager (`CredReadW`/`CredWriteW`/`CredDeleteW`),
//!   falling back to [`LocalVault`] if Credential Manager is unavailable.
//! - **Linux**: Secret Service via `secret-tool` when a D-Bus session is
//!   present and reachable, falling back to [`LocalVault`] on headless or
//!   minimal Linux desktops without a keyring daemon.

use crate::credentials::vault::LocalVault;
use crate::secitem::GenericPasswords;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use zeroize::Zeroizing;

/// Which local storage backend is active for saving and loading secrets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretStoreBackend {
    MacosKeychain,
    WindowsCredentialManager,
    LinuxSecretService,
    LocalVault,
}

/// Validates a `(service, account)` key pair before touching any backend.
pub(crate) fn validate_secret_key(service: &str, account: &str) -> Result<(), String> {
    for (label, value) in [("service", service), ("account", account)] {
        if value.is_empty()
            || value.len() > 256
            || value.chars().any(|c| c.is_control() || c == '\0')
        {
            return Err(format!("Invalid credential {label} identifier"));
        }
    }
    Ok(())
}

/// Unified local secret store exposing one API across all desktop platforms
/// and the encrypted local vault fallback.
pub(crate) struct UnifiedSecretStore {
    backend: SecretStoreBackend,
    inner: Arc<dyn GenericPasswords>,
}

impl UnifiedSecretStore {
    /// Opens the best available local secret store for the current host,
    /// falling back to the encrypted local vault when no OS keyring exists.
    pub(crate) fn open_system() -> Result<Self, String> {
        #[cfg(target_os = "macos")]
        {
            if crate::harness::login_keychain::refusal().is_none() {
                return Ok(Self {
                    backend: SecretStoreBackend::MacosKeychain,
                    inner: Arc::new(crate::secitem::SecItems),
                });
            }
        }

        #[cfg(windows)]
        {
            if windows_cred::is_available() {
                return Ok(Self {
                    backend: SecretStoreBackend::WindowsCredentialManager,
                    inner: Arc::new(windows_cred::WindowsCredStore),
                });
            }
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            if let Some(store) = linux_secret_service::try_open() {
                return Ok(Self {
                    backend: SecretStoreBackend::LinuxSecretService,
                    inner: Arc::new(store),
                });
            }
        }

        let vault = LocalVault::open_default()?;
        Ok(Self {
            backend: SecretStoreBackend::LocalVault,
            inner: Arc::new(vault),
        })
    }

    /// Constructs a store explicitly backed by a [`LocalVault`] at `dir` (for tests).
    #[cfg(test)]
    pub(crate) fn local_vault_at(dir: std::path::PathBuf) -> Self {
        Self {
            backend: SecretStoreBackend::LocalVault,
            inner: Arc::new(LocalVault::at_dir(dir)),
        }
    }

    pub(crate) fn backend(&self) -> SecretStoreBackend {
        self.backend
    }

    pub(crate) fn as_generic_passwords(&self) -> Arc<dyn GenericPasswords> {
        Arc::clone(&self.inner)
    }

    /// Saves or replaces a secret for `(service, account)`.
    pub(crate) fn save(&self, service: &str, account: &str, secret: &str) -> Result<(), String> {
        validate_secret_key(service, account)?;
        self.inner.delete(service, account)?;
        self.inner.add(service, account, secret.as_bytes())
    }

    /// Loads a secret as a wiping UTF-8 buffer, or `None` when absent.
    pub(crate) fn load(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<String>>, String> {
        validate_secret_key(service, account)?;
        let Some(bytes) = self.inner.read(service, account)? else {
            return Ok(None);
        };
        let bytes = Zeroizing::new(bytes);
        let text = String::from_utf8(bytes.to_vec())
            .map_err(|_| "Stored credential is not valid UTF-8".to_string())?;
        let trimmed = text.trim_end_matches(['\r', '\n']).to_string();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Zeroizing::new(trimmed)))
        }
    }

    /// Checks whether a secret exists without decrypting where supported.
    pub(crate) fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
        validate_secret_key(service, account)?;
        self.inner.exists(service, account)
    }

    /// Deletes a secret if present.
    pub(crate) fn delete(&self, service: &str, account: &str) -> Result<(), String> {
        validate_secret_key(service, account)?;
        self.inner.delete(service, account)
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod linux_secret_service {
    use crate::engine::process::{build_capture_command, find_external_tool, run_bounded_capped};
    use crate::secitem::GenericPasswords;
    use std::time::Duration;
    use zeroize::Zeroizing;

    const SECRET_TOOL_TIMEOUT: Duration = Duration::from_secs(3);
    const MAX_SECRET_BYTES: usize = 8192;

    pub(super) struct LinuxSecretServiceStore {
        tool: String,
    }

    /// Returns `Some` only when `secret-tool` is installed, a D-Bus session
    /// address is present, and a quick non-interactive search succeeds.
    pub(super) fn try_open() -> Option<LinuxSecretServiceStore> {
        let dbus = std::env::var_os("DBUS_SESSION_BUS_ADDRESS")?;
        if dbus.is_empty() {
            return None;
        }
        let tool = find_external_tool("secret-tool")?;
        let cmd = build_capture_command(
            &tool,
            &[
                "search",
                "service",
                "dev.vbcr.waylode.probe",
                "account",
                "probe",
            ],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "secret-tool", SECRET_TOOL_TIMEOUT, None, 2048).ok()?;
        let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
        if stderr.contains("cannot autolaunch")
            || stderr.contains("no such interface")
            || stderr.contains("not provided by any .service")
            || stderr.contains("failed to execute")
            || stderr.contains("dbus")
        {
            return None;
        }
        Some(LinuxSecretServiceStore { tool })
    }

    impl GenericPasswords for LinuxSecretServiceStore {
        fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
            let cmd = build_capture_command(
                &self.tool,
                &["lookup", "service", service, "account", account],
                None,
                &[],
                None,
                None,
            );
            let out = run_bounded_capped(
                cmd,
                "secret-tool",
                SECRET_TOOL_TIMEOUT,
                None,
                MAX_SECRET_BYTES,
            )
            .map_err(|e| format!("Secret service read failed: {}", e.into_message()))?;
            if !out.success {
                return Ok(None);
            }
            let raw = Zeroizing::new(out.stdout);
            let trimmed = String::from_utf8(raw.to_vec())
                .map_err(|_| "Stored secret is not valid UTF-8".to_string())?;
            let clean = trimmed.trim_end_matches(['\r', '\n']);
            if clean.is_empty() {
                Ok(None)
            } else {
                Ok(Some(clean.as_bytes().to_vec()))
            }
        }

        fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
            let cmd = build_capture_command(
                &self.tool,
                &["search", "service", service, "account", account],
                None,
                &[],
                None,
                None,
            );
            let out = run_bounded_capped(
                cmd,
                "secret-tool",
                SECRET_TOOL_TIMEOUT,
                None,
                MAX_SECRET_BYTES,
            )
            .map_err(|e| format!("Secret service probe failed: {}", e.into_message()))?;
            if !out.success {
                return Ok(false);
            }
            let combined = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(combined.contains("attribute.service") || combined.contains(service))
        }

        fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            let label = format!("Waylode ({service})");
            let cmd = build_capture_command(
                &self.tool,
                &[
                    "store", "--label", &label, "service", service, "account", account,
                ],
                None,
                &[],
                None,
                None,
            );
            let out =
                run_bounded_capped(cmd, "secret-tool", SECRET_TOOL_TIMEOUT, Some(secret), 2048)
                    .map_err(|e| format!("Secret service store failed: {}", e.into_message()))?;
            if !out.success {
                return Err(format!(
                    "Secret service refused to store credential: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(())
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), String> {
            let cmd = build_capture_command(
                &self.tool,
                &["clear", "service", service, "account", account],
                None,
                &[],
                None,
                None,
            );
            let _ = run_bounded_capped(cmd, "secret-tool", SECRET_TOOL_TIMEOUT, None, 2048)
                .map_err(|e| format!("Secret service delete failed: {}", e.into_message()))?;
            Ok(())
        }
    }
}

#[cfg(windows)]
mod windows_cred {
    use crate::secitem::GenericPasswords;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };

    pub(super) struct WindowsCredStore;

    fn target_name(service: &str, account: &str) -> Vec<u16> {
        OsStr::new(&format!("{service}:{account}"))
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub(super) fn is_available() -> bool {
        let target = target_name("dev.vbcr.waylode.probe", "probe");
        let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();
        // SAFETY: `target` is null-terminated UTF-16 and `cred_ptr` is a valid out-pointer.
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
        if ok != 0 {
            if !cred_ptr.is_null() {
                // SAFETY: `cred_ptr` was allocated by `CredReadW`.
                unsafe { CredFree(cred_ptr.cast()) };
            }
            return true;
        }
        // SAFETY: `GetLastError` has no preconditions.
        let err = unsafe { GetLastError() };
        err == ERROR_NOT_FOUND
    }

    impl GenericPasswords for WindowsCredStore {
        fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
            let target = target_name(service, account);
            let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();
            // SAFETY: `target` is null-terminated UTF-16 and `cred_ptr` is a valid out-pointer.
            let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
            if ok == 0 {
                // SAFETY: `GetLastError` has no preconditions.
                let err = unsafe { GetLastError() };
                if err == ERROR_NOT_FOUND {
                    return Ok(None);
                }
                return Err(format!(
                    "Windows Credential Manager read failed (code {err})"
                ));
            }
            if cred_ptr.is_null() {
                return Ok(None);
            }
            // SAFETY: `cred_ptr` is non-null and initialized by `CredReadW`.
            let secret = unsafe {
                let cred = &*cred_ptr;
                let len = cred.CredentialBlobSize as usize;
                let data = if len == 0 || cred.CredentialBlob.is_null() {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(cred.CredentialBlob, len).to_vec()
                };
                CredFree(cred_ptr.cast());
                data
            };
            Ok(Some(secret))
        }

        fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
            let target = target_name(service, account);
            let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();
            // SAFETY: `target` is null-terminated UTF-16 and `cred_ptr` is a valid out-pointer.
            let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
            if ok == 0 {
                // SAFETY: `GetLastError` has no preconditions.
                let err = unsafe { GetLastError() };
                if err == ERROR_NOT_FOUND {
                    return Ok(false);
                }
                return Err(format!(
                    "Windows Credential Manager probe failed (code {err})"
                ));
            }
            if !cred_ptr.is_null() {
                // SAFETY: `cred_ptr` was allocated by `CredReadW`.
                unsafe { CredFree(cred_ptr.cast()) };
            }
            Ok(true)
        }

        fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            let mut target = target_name(service, account);
            let mut user = OsStr::new(account)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect::<Vec<u16>>();
            let mut blob = zeroize::Zeroizing::new(secret.to_vec());
            let blob_len = u32::try_from(blob.len()).map_err(|_| {
                "Credential exceeds Windows Credential Manager size limit".to_string()
            })?;
            let cred = CREDENTIALW {
                Flags: 0,
                Type: CRED_TYPE_GENERIC,
                TargetName: target.as_mut_ptr(),
                Comment: ptr::null_mut(),
                LastWritten: windows_sys::Win32::Foundation::FILETIME {
                    dwLowDateTime: 0,
                    dwHighDateTime: 0,
                },
                CredentialBlobSize: blob_len,
                CredentialBlob: blob.as_mut_ptr(),
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                AttributeCount: 0,
                Attributes: ptr::null_mut(),
                TargetAlias: ptr::null_mut(),
                UserName: user.as_mut_ptr(),
            };
            // SAFETY: all pointers in `cred` live for the duration of `CredWriteW`.
            let ok = unsafe { CredWriteW(&cred, 0) };
            if ok == 0 {
                // SAFETY: `GetLastError` has no preconditions.
                let err = unsafe { GetLastError() };
                return Err(format!(
                    "Windows Credential Manager write failed (code {err})"
                ));
            }
            Ok(())
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), String> {
            let target = target_name(service, account);
            // SAFETY: `target` is null-terminated UTF-16.
            let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
            if ok == 0 {
                // SAFETY: `GetLastError` has no preconditions.
                let err = unsafe { GetLastError() };
                if err != ERROR_NOT_FOUND {
                    return Err(format!(
                        "Windows Credential Manager delete failed (code {err})"
                    ));
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_store_local_vault_round_trips_save_load_exists_delete() {
        let dir = tempfile::tempdir().unwrap();
        let store = UnifiedSecretStore::local_vault_at(dir.path().join("vault"));
        assert_eq!(store.backend(), SecretStoreBackend::LocalVault);
        assert_eq!(store.exists("svc.test", "user1").unwrap(), false);

        store
            .save("svc.test", "user1", "glpat-test-secret-123")
            .unwrap();
        assert_eq!(store.exists("svc.test", "user1").unwrap(), true);
        let loaded = store.load("svc.test", "user1").unwrap().unwrap();
        assert_eq!(loaded.as_str(), "glpat-test-secret-123");

        // Overwrite works cleanly.
        store
            .save("svc.test", "user1", "glpat-test-secret-456")
            .unwrap();
        let updated = store.load("svc.test", "user1").unwrap().unwrap();
        assert_eq!(updated.as_str(), "glpat-test-secret-456");

        store.delete("svc.test", "user1").unwrap();
        assert_eq!(store.exists("svc.test", "user1").unwrap(), false);
        assert!(store.load("svc.test", "user1").unwrap().is_none());
    }

    #[test]
    fn validate_secret_key_rejects_empty_and_control_chars() {
        assert!(validate_secret_key("", "acct").is_err());
        assert!(validate_secret_key("svc", "").is_err());
        assert!(validate_secret_key("svc\n", "acct").is_err());
        assert!(validate_secret_key("svc", "acct\0").is_err());
        assert!(validate_secret_key("svc", "acct").is_ok());
    }
}
