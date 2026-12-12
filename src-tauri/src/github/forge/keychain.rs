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

    #[cfg(windows)]
    {
        let _ = (
            KEYCHAIN_TIMEOUT,
            build_capture_command,
            run_bounded_capped,
            Path::new(""),
        );
        windows_cred::load_non_interactive(service, account)
    }

    #[cfg(all(not(unix), not(windows)))]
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

/// Decodes a Windows Credential Manager `CredentialBlob` (which may be UTF-16LE
/// from Windows Credential Manager UI / `cmdkey` or UTF-8 from cross-platform
/// writers), bounding size and wrapping the secret in `Zeroizing<String>`.
#[cfg(any(windows, test))]
fn decode_windows_credential_blob(bytes: &[u8]) -> Result<Option<Zeroizing<String>>, String> {
    if bytes.is_empty() {
        return Ok(None);
    }
    if bytes.len() > MAX_SECRET_BYTES {
        return Err("Stored token exceeds maximum size".to_string());
    }
    let copied = Zeroizing::new(bytes.to_vec());
    let decoded = if copied.len() % 2 == 0 && copied.contains(&0) {
        let units = Zeroizing::new(
            copied
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect::<Vec<u16>>(),
        );
        Zeroizing::new(
            String::from_utf16(&units)
                .map_err(|_| "Stored token is not valid UTF-16".to_string())?,
        )
    } else {
        Zeroizing::new(
            String::from_utf8(copied.to_vec())
                .map_err(|_| "Stored token is not valid UTF-8".to_string())?,
        )
    };
    let trimmed = decoded.trim_end_matches(['\0', '\r', '\n']).to_string();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(Zeroizing::new(trimmed)))
    }
}

#[cfg(windows)]
mod windows_cred {
    use super::*;
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{
        GetLastError, ERROR_NOT_FOUND, ERROR_NO_SUCH_LOGON_SESSION,
    };
    use windows_sys::Win32::Security::Credentials::{
        CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC,
    };

    struct CredGuard(*mut CREDENTIALW);
    impl Drop for CredGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: pointer was returned by CredReadW and must be freed via CredFree.
                unsafe {
                    CredFree(self.0 as *const c_void);
                }
            }
        }
    }

    fn wide_nul(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    fn read_wide_ptr(ptr: *const u16) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        // SAFETY: ptr is a NUL-terminated UTF-16 string owned by the CREDENTIALW allocation.
        let mut len = 0usize;
        unsafe {
            while *ptr.add(len) != 0 && len < 1024 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            Some(String::from_utf16_lossy(slice))
        }
    }

    fn read_target(
        target: &str,
        expected_account: Option<&str>,
    ) -> Result<Option<Zeroizing<String>>, String> {
        let wide_target = wide_nul(target);
        let mut cred_ptr: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: wide_target is NUL-terminated; CredReadW is non-interactive and allocates cred_ptr.
        let ok = unsafe { CredReadW(wide_target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
        if ok == 0 {
            // SAFETY: GetLastError reads the calling thread's last-error code.
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND || err == ERROR_NO_SUCH_LOGON_SESSION {
                return Ok(None);
            }
            return Err(format!(
                "Windows Credential Manager read failed (error {err})"
            ));
        }
        if cred_ptr.is_null() {
            return Ok(None);
        }
        let _guard = CredGuard(cred_ptr);
        // SAFETY: cred_ptr is non-null and valid until _guard drops.
        let cred = unsafe { &*cred_ptr };
        if let Some(expected) = expected_account {
            if let Some(user_name) = read_wide_ptr(cred.UserName) {
                if !user_name.is_empty() && !user_name.eq_ignore_ascii_case(expected) {
                    return Ok(None);
                }
            }
        }
        if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
            return Ok(None);
        }
        let size = cred.CredentialBlobSize as usize;
        if size > MAX_SECRET_BYTES {
            return Err("Stored token exceeds maximum size".to_string());
        }
        // SAFETY: CredentialBlob is valid for CredentialBlobSize bytes while _guard is live.
        let blob = unsafe { std::slice::from_raw_parts(cred.CredentialBlob, size) };
        decode_windows_credential_blob(blob)
    }

    pub(super) fn load_non_interactive(
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<String>>, String> {
        let scoped = format!("{service}:{account}");
        if let Some(secret) = read_target(&scoped, None)? {
            return Ok(Some(secret));
        }
        read_target(service, Some(account))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_windows_credential_blob_handles_utf16le_and_utf8() {
        let utf16_bytes: Vec<u8> = "sample-cred-value\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let decoded = decode_windows_credential_blob(&utf16_bytes)
            .unwrap()
            .expect("utf16 credential");
        assert_eq!(decoded.as_str(), "sample-cred-value");

        let utf8_decoded = decode_windows_credential_blob(b"sample-utf8-value\n")
            .unwrap()
            .expect("utf8 credential");
        assert_eq!(utf8_decoded.as_str(), "sample-utf8-value");

        assert!(decode_windows_credential_blob(&[]).unwrap().is_none());
        assert!(decode_windows_credential_blob(&[0, 0]).unwrap().is_none());
        let oversized = vec![b'a'; MAX_SECRET_BYTES + 1];
        assert!(decode_windows_credential_blob(&oversized).is_err());
    }

    #[test]
    fn validate_keychain_field_rejects_empty_and_control_chars() {
        assert!(validate_keychain_field("waylode-github").is_ok());
        assert!(validate_keychain_field("").is_err());
        assert!(validate_keychain_field("bad\nfield").is_err());
        assert!(validate_keychain_field("bad\0field").is_err());
    }
}
