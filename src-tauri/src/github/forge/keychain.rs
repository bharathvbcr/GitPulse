//! Cross-platform OS credential vault for multi-forge and issue tracker tokens.
//!
//! - **macOS**: Uses in-process `Security.framework` via [`crate::secitem::SecItems`]
//!   under app-owned `dev.vbcr.waylode.*` service names so sandboxed agent lanes cannot
//!   read tokens with `/usr/bin/security`. Pre-existing `com.gitpulse.desktop.*` items
//!   created by `/usr/bin/security` are read once, copied into an app-owned item, and
//!   deleted (never updated in place).
//! - **Windows**: Uses in-process Windows Credential Manager (`CredReadW`, `CredWriteW`,
//!   `CredDeleteW`) via `windows-sys`.
//! - **Linux**: Uses `secret-tool` (`lookup`, `store` via stdin, `clear`), never passing
//!   secrets in process arguments, and returning clear errors when no Secret Service
//!   daemon is available.
//!
//! Non-interactive reads respect [`crate::harness::login_keychain::refusal`] on macOS,
//! wrap every in-memory secret in [`Zeroizing<String>`], and never return raw secrets
//! across the Tauri IPC boundary.

use super::validate_forge_token;
#[cfg(unix)]
use crate::engine::process::{build_capture_command, run_bounded_capped};
use crate::secitem::GenericPasswords;
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::time::Duration;
use zeroize::{Zeroize, Zeroizing};

#[cfg(unix)]
const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SECRET_BYTES: usize = 8192;

pub const GITLAB_APP_SERVICE: &str = "dev.vbcr.waylode.forge.gitlab";
pub const BITBUCKET_APP_SERVICE: &str = "dev.vbcr.waylode.forge.bitbucket";
pub const LINEAR_APP_SERVICE: &str = "dev.vbcr.waylode.tracker.linear";
pub const JIRA_APP_SERVICE: &str = "dev.vbcr.waylode.tracker.jira";
pub const TRELLO_APP_SERVICE: &str = "dev.vbcr.waylode.tracker.trello";

pub const GITLAB_LEGACY_SERVICE: &str = "com.gitpulse.desktop.forge.gitlab";
pub const BITBUCKET_LEGACY_SERVICE: &str = "com.gitpulse.desktop.forge.bitbucket";
pub const LINEAR_LEGACY_SERVICE: &str = "com.gitpulse.desktop.tracker.linear";
pub const JIRA_LEGACY_SERVICE: &str = "com.gitpulse.desktop.tracker.jira";
pub const TRELLO_LEGACY_SERVICE: &str = "com.gitpulse.desktop.tracker.trello";

/// Supported third-party forge and issue-tracker integrations managed by the credential vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationProvider {
    Gitlab,
    Bitbucket,
    Linear,
    Jira,
    Trello,
}

impl IntegrationProvider {
    /// App-owned OS credential service name.
    pub fn service(self) -> &'static str {
        match self {
            Self::Gitlab => GITLAB_APP_SERVICE,
            Self::Bitbucket => BITBUCKET_APP_SERVICE,
            Self::Linear => LINEAR_APP_SERVICE,
            Self::Jira => JIRA_APP_SERVICE,
            Self::Trello => TRELLO_APP_SERVICE,
        }
    }

    /// Pre-migration legacy service name created by `/usr/bin/security` or earlier releases.
    pub fn legacy_service(self) -> &'static str {
        match self {
            Self::Gitlab => GITLAB_LEGACY_SERVICE,
            Self::Bitbucket => BITBUCKET_LEGACY_SERVICE,
            Self::Linear => LINEAR_LEGACY_SERVICE,
            Self::Jira => JIRA_LEGACY_SERVICE,
            Self::Trello => TRELLO_LEGACY_SERVICE,
        }
    }

    /// Environment variable fallbacks for this provider, in precedence order.
    pub fn env_vars(self) -> &'static [&'static str] {
        match self {
            Self::Gitlab => &["GITLAB_TOKEN", "GL_TOKEN"],
            Self::Bitbucket => &["BITBUCKET_TOKEN", "BITBUCKET_APP_PASSWORD"],
            Self::Linear => &["LINEAR_API_KEY"],
            Self::Jira => &["JIRA_API_TOKEN"],
            Self::Trello => &["TRELLO_TOKEN"],
        }
    }

    /// Default account key when the caller does not specify a host or account.
    pub fn default_account(self) -> &'static str {
        match self {
            Self::Gitlab => "gitlab.com",
            Self::Bitbucket => "bitbucket.org",
            Self::Linear => "linear",
            Self::Jira => "jira",
            Self::Trello => "trello",
        }
    }

    /// Human-readable display name.
    pub fn label(self) -> &'static str {
        match self {
            Self::Gitlab => "GitLab",
            Self::Bitbucket => "Bitbucket",
            Self::Linear => "Linear",
            Self::Jira => "Jira",
            Self::Trello => "Trello",
        }
    }
}

/// Where an integration's credential is currently resolved from.
/// Never carries the secret itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialSource {
    Keychain,
    Env,
    None,
}

/// Non-secret credential status returned to the webview for Settings → Integrations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationCredentialStatus {
    pub provider: IntegrationProvider,
    pub account: String,
    pub saved: bool,
    pub source: CredentialSource,
}

/// Maps an app-owned service name to its legacy `com.gitpulse.desktop.*` counterpart.
pub(crate) fn legacy_service_for(service: &str) -> Option<&'static str> {
    match service {
        GITLAB_APP_SERVICE => Some(GITLAB_LEGACY_SERVICE),
        BITBUCKET_APP_SERVICE => Some(BITBUCKET_LEGACY_SERVICE),
        LINEAR_APP_SERVICE => Some(LINEAR_LEGACY_SERVICE),
        JIRA_APP_SERVICE => Some(JIRA_LEGACY_SERVICE),
        TRELLO_APP_SERVICE => Some(TRELLO_LEGACY_SERVICE),
        _ => None,
    }
}

/// Normalizes an optional account/host string into a validated keychain account key.
pub(crate) fn resolve_account(
    provider: IntegrationProvider,
    account: Option<&str>,
) -> Result<String, String> {
    let resolved = account
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| provider.default_account());
    validate_keychain_field(resolved)?;
    Ok(resolved.to_string())
}

pub(crate) fn validate_keychain_field(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 256 || value.chars().any(|c| c.is_control() || c == '\0') {
        return Err("Invalid keychain field".to_string());
    }
    Ok(())
}

fn decode_and_validate_bytes(mut bytes: Vec<u8>) -> Result<Option<Zeroizing<String>>, String> {
    if bytes.len() > MAX_SECRET_BYTES {
        bytes.zeroize();
        return Err("Stored token exceeds safety size limit".to_string());
    }
    let decoded = match String::from_utf8(bytes) {
        Ok(s) => Zeroizing::new(s),
        Err(err) => {
            let mut raw = err.into_bytes();
            raw.zeroize();
            return Err("Stored token is not valid UTF-8".to_string());
        }
    };
    let trimmed = decoded.trim_end_matches(['\r', '\n']).trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let clean = validate_forge_token(trimmed)?;
    Ok(Some(Zeroizing::new(clean.to_string())))
}

// ---------------------------------------------------------------------------
// GenericPasswords seam (shared by macOS SecItems, Windows CredManager, and
// in-memory unit tests via MemGenericPasswords)
// ---------------------------------------------------------------------------

/// Writes `secret` under `service` using delete-then-add (never updating an existing
/// item in place so macOS access lists are never inherited), verifies read-back,
/// and best-effort removes any legacy item.
pub(crate) fn save_with_store<F>(
    items: &dyn GenericPasswords,
    service: &str,
    legacy_service: Option<&str>,
    account: &str,
    secret: &str,
    remove_legacy: F,
) -> Result<(), String>
where
    F: Fn(&str, &str) -> Result<(), String>,
{
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    let clean = validate_forge_token(secret)?;

    items
        .delete(service, account)
        .map_err(|e| format!("Could not replace credential in vault: {e}"))?;
    items
        .add(service, account, clean.as_bytes())
        .map_err(|e| format!("Could not save credential in vault: {e}"))?;

    match items
        .read(service, account)
        .map_err(|e| format!("Could not verify saved credential: {e}"))?
    {
        Some(bytes) => match decode_and_validate_bytes(bytes)? {
            Some(stored) if stored.as_str() == clean => {}
            _ => {
                return Err(
                    "The credential vault did not retain the saved token; please try again."
                        .to_string(),
                );
            }
        },
        None => {
            return Err(
                "The credential vault did not retain the saved token; please try again."
                    .to_string(),
            );
        }
    }

    if let Some(legacy) = legacy_service {
        if legacy != service {
            if let Err(err) = remove_legacy(legacy, account) {
                log::warn!(
                    target: "forge_keychain",
                    "legacy credential ({legacy}) was not removed after save: {err}"
                );
            }
        }
    }
    Ok(())
}

/// Reads the secret for `(service, account)` from `items`. When absent and a
/// `legacy_service` is configured, reads the legacy item once, copies it into
/// `items` under the app-owned `service` (delete-then-add + read-back), and
/// deletes the legacy item once the copy succeeds.
pub(crate) fn load_with_store<R, D>(
    items: &dyn GenericPasswords,
    service: &str,
    legacy_service: Option<&str>,
    account: &str,
    read_legacy: R,
    remove_legacy: D,
) -> Result<Option<Zeroizing<String>>, String>
where
    R: Fn(&str, &str) -> Result<Option<Zeroizing<String>>, String>,
    D: Fn(&str, &str) -> Result<(), String>,
{
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;

    if let Some(bytes) = items
        .read(service, account)
        .map_err(|e| format!("Credential vault read failed: {e}"))?
    {
        return decode_and_validate_bytes(bytes);
    }

    if let Some(legacy) = legacy_service {
        if legacy != service {
            if let Some(secret) = read_legacy(legacy, account)? {
                let clean = validate_forge_token(&secret)?;
                let validated = Zeroizing::new(clean.to_string());
                match save_with_store(
                    items,
                    service,
                    Some(legacy),
                    account,
                    &validated,
                    &remove_legacy,
                ) {
                    Ok(()) => {}
                    Err(err) => {
                        log::warn!(
                            target: "forge_keychain",
                            "could not migrate legacy credential ({legacy}) to {service}: {err}"
                        );
                    }
                }
                return Ok(Some(validated));
            }
        }
    }

    Ok(None)
}

/// Checks whether a credential exists under `service` or `legacy_service` without
/// returning the secret.
pub(crate) fn exists_with_store<E>(
    items: &dyn GenericPasswords,
    service: &str,
    legacy_service: Option<&str>,
    account: &str,
    exists_legacy: E,
) -> Result<bool, String>
where
    E: Fn(&str, &str) -> Result<bool, String>,
{
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;

    if items
        .exists(service, account)
        .map_err(|e| format!("Credential vault status check failed: {e}"))?
    {
        return Ok(true);
    }

    if let Some(legacy) = legacy_service {
        if legacy != service && exists_legacy(legacy, account)? {
            return Ok(true);
        }
    }

    Ok(false)
}

/// Deletes the credential under both `service` and `legacy_service` (if any) so a
/// deleted token cannot reappear from a legacy item.
pub(crate) fn delete_with_store<D>(
    items: &dyn GenericPasswords,
    service: &str,
    legacy_service: Option<&str>,
    account: &str,
    remove_legacy: D,
) -> Result<(), String>
where
    D: Fn(&str, &str) -> Result<(), String>,
{
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;

    let mut first_err = items
        .delete(service, account)
        .map_err(|e| format!("Could not remove credential from vault: {e}"))
        .err();

    if let Some(legacy) = legacy_service {
        if legacy != service {
            if let Err(err) = remove_legacy(legacy, account) {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
    }

    match first_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// macOS backend: Security.framework via SecItems + legacy /usr/bin/security
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use crate::secitem::SecItems;
    use std::path::Path;

    const SECURITY_BIN: &str = "/usr/bin/security";

    fn read_legacy_security(
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<String>>, String> {
        if crate::harness::login_keychain::refusal().is_some() || !Path::new(SECURITY_BIN).is_file()
        {
            return Ok(None);
        }
        let cmd = build_capture_command(
            SECURITY_BIN,
            &["find-generic-password", "-s", service, "-a", account, "-w"],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "security", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES)
            .map_err(|e| format!("Keychain legacy read failed: {}", e.into_message()))?;
        if !out.success {
            return Ok(None);
        }
        decode_and_validate_bytes(out.stdout)
    }

    fn exists_legacy_security(service: &str, account: &str) -> Result<bool, String> {
        if crate::harness::login_keychain::refusal().is_some() || !Path::new(SECURITY_BIN).is_file()
        {
            return Ok(false);
        }
        let cmd = build_capture_command(
            SECURITY_BIN,
            &["find-generic-password", "-s", service, "-a", account],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "security", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES)
            .map_err(|e| format!("Keychain legacy check failed: {}", e.into_message()))?;
        Ok(out.success)
    }

    fn delete_legacy_security(service: &str, account: &str) -> Result<(), String> {
        if !Path::new(SECURITY_BIN).is_file() {
            return Ok(());
        }
        let cmd = build_capture_command(
            SECURITY_BIN,
            &["delete-generic-password", "-s", service, "-a", account],
            None,
            &[],
            None,
            None,
        );
        let _ = run_bounded_capped(cmd, "security", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES)
            .map_err(|e| format!("Keychain legacy delete failed: {}", e.into_message()))?;
        Ok(())
    }

    pub(super) fn load_non_interactive(
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<String>>, String> {
        if crate::harness::login_keychain::refusal().is_some() {
            return Ok(None);
        }
        load_with_store(
            &SecItems,
            service,
            legacy_service_for(service),
            account,
            read_legacy_security,
            delete_legacy_security,
        )
    }

    pub(super) fn exists_non_interactive(service: &str, account: &str) -> Result<bool, String> {
        if crate::harness::login_keychain::refusal().is_some() {
            return Ok(false);
        }
        exists_with_store(
            &SecItems,
            service,
            legacy_service_for(service),
            account,
            exists_legacy_security,
        )
    }

    pub(super) fn save_secret(service: &str, account: &str, secret: &str) -> Result<(), String> {
        save_with_store(
            &SecItems,
            service,
            legacy_service_for(service),
            account,
            secret,
            delete_legacy_security,
        )
    }

    pub(super) fn delete_secret(service: &str, account: &str) -> Result<(), String> {
        delete_with_store(
            &SecItems,
            service,
            legacy_service_for(service),
            account,
            delete_legacy_security,
        )
    }
}

// ---------------------------------------------------------------------------
// Linux backend: libsecret `secret-tool` (lookup, store via stdin, clear)
// ---------------------------------------------------------------------------

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use super::*;

    const SECRET_SERVICE_UNAVAILABLE_MSG: &str =
        "Linux Secret Service (secret-tool / libsecret) is unavailable. Install libsecret-tools and start a keyring daemon (such as gnome-keyring or KWallet), or set the provider environment variable.";

    pub(super) fn classify_secret_tool_stderr(stderr: &[u8]) -> Option<String> {
        let text = String::from_utf8_lossy(stderr);
        let lower = text.to_ascii_lowercase();
        if lower.contains("cannot autolaunch d-bus")
            || lower.contains("no such interface")
            || lower.contains("org.freedesktop.secrets")
            || lower.contains("serviceunknown")
            || lower.contains("dbus_session_bus_address")
            || lower.contains("cannot create an item in a locked collection")
            || lower.contains("failed to connect to bus")
        {
            return Some(SECRET_SERVICE_UNAVAILABLE_MSG.to_string());
        }
        None
    }

    fn find_secret_tool() -> Result<String, String> {
        crate::engine::process::find_external_tool("secret-tool")
            .ok_or_else(|| SECRET_SERVICE_UNAVAILABLE_MSG.to_string())
    }

    fn lookup_one(
        tool: &str,
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<String>>, String> {
        let cmd = build_capture_command(
            tool,
            &["lookup", "service", service, "account", account],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "secret-tool", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES)
            .map_err(|e| format!("Secret service read failed: {}", e.into_message()))?;
        if !out.success {
            if let Some(msg) = classify_secret_tool_stderr(&out.stderr) {
                return Err(msg);
            }
            return Ok(None);
        }
        decode_and_validate_bytes(out.stdout)
    }

    fn store_one(tool: &str, service: &str, account: &str, secret: &str) -> Result<(), String> {
        let label = format!("Waylode ({service})");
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
        // Secret is passed via stdin only — never in process command-line arguments.
        let out = run_bounded_capped(
            cmd,
            "secret-tool",
            KEYCHAIN_TIMEOUT,
            Some(secret.as_bytes()),
            MAX_SECRET_BYTES,
        )
        .map_err(|e| format!("Secret service write failed: {}", e.into_message()))?;
        if !out.success {
            if let Some(msg) = classify_secret_tool_stderr(&out.stderr) {
                return Err(msg);
            }
            let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(if detail.is_empty() {
                "Secret service refused to store credential".to_string()
            } else {
                format!("Secret service refused to store credential: {detail}")
            });
        }
        Ok(())
    }

    fn clear_one(tool: &str, service: &str, account: &str) -> Result<(), String> {
        let cmd = build_capture_command(
            tool,
            &["clear", "service", service, "account", account],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "secret-tool", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES)
            .map_err(|e| format!("Secret service delete failed: {}", e.into_message()))?;
        if !out.success {
            if let Some(msg) = classify_secret_tool_stderr(&out.stderr) {
                return Err(msg);
            }
            let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(if detail.is_empty() {
                "Secret service refused to delete credential".to_string()
            } else {
                format!("Secret service refused to delete credential: {detail}")
            });
        }
        Ok(())
    }

    pub(super) fn load_non_interactive(
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<String>>, String> {
        let Ok(tool) = find_secret_tool() else {
            return Ok(None);
        };
        if let Some(secret) = lookup_one(&tool, service, account)? {
            return Ok(Some(secret));
        }
        if let Some(legacy) = legacy_service_for(service) {
            if let Some(secret) = lookup_one(&tool, legacy, account)? {
                if store_one(&tool, service, account, &secret).is_ok() {
                    let _ = clear_one(&tool, legacy, account);
                }
                return Ok(Some(secret));
            }
        }
        Ok(None)
    }

    pub(super) fn exists_non_interactive(service: &str, account: &str) -> Result<bool, String> {
        let Ok(tool) = find_secret_tool() else {
            return Ok(false);
        };
        match lookup_one(&tool, service, account) {
            Ok(Some(_)) => return Ok(true),
            Ok(None) => {}
            Err(_) => return Ok(false),
        }
        if let Some(legacy) = legacy_service_for(service) {
            if let Ok(Some(_)) = lookup_one(&tool, legacy, account) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn save_secret(service: &str, account: &str, secret: &str) -> Result<(), String> {
        let clean = validate_forge_token(secret)?;
        let tool = find_secret_tool()?;
        store_one(&tool, service, account, clean)?;
        if let Some(legacy) = legacy_service_for(service) {
            let _ = clear_one(&tool, legacy, account);
        }
        Ok(())
    }

    pub(super) fn delete_secret(service: &str, account: &str) -> Result<(), String> {
        let tool = find_secret_tool()?;
        clear_one(&tool, service, account)?;
        if let Some(legacy) = legacy_service_for(service) {
            let _ = clear_one(&tool, legacy, account);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Windows backend: in-process Windows Credential Manager (CredReadW/Write/Delete)
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };

    struct WinCredGuard(*mut CREDENTIALW);

    impl Drop for WinCredGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `CredReadW` and must be freed with `CredFree`.
                unsafe { CredFree(self.0 as *const c_void) };
            }
        }
    }

    struct WinCredStore;

    fn encode_wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn target_name(service: &str, account: &str) -> Vec<u16> {
        encode_wide(&format!("{service}:{account}"))
    }

    impl GenericPasswords for WinCredStore {
        fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
            let target = target_name(service, account);
            let mut cred_ptr: *mut CREDENTIALW = std::ptr::null_mut();
            // SAFETY: `target` is null-terminated UTF-16 and `cred_ptr` receives an allocated credential.
            let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
            if ok == 0 {
                // SAFETY: `GetLastError` is thread-safe and reads the calling thread's error code.
                let err = unsafe { GetLastError() };
                if err == ERROR_NOT_FOUND {
                    return Ok(None);
                }
                return Err(format!(
                    "Windows Credential Manager read failed (error {err})"
                ));
            }
            let _guard = WinCredGuard(cred_ptr);
            // SAFETY: `CredReadW` succeeded so `cred_ptr` is valid for reading until `_guard` drops.
            let cred = unsafe { &*cred_ptr };
            let len = cred.CredentialBlobSize as usize;
            if len > MAX_SECRET_BYTES {
                return Err("Stored credential exceeds safety size limit".to_string());
            }
            if len == 0 || cred.CredentialBlob.is_null() {
                return Ok(Some(Vec::new()));
            }
            // SAFETY: `CredentialBlob` points to `len` readable bytes owned by `cred_ptr`.
            let slice = unsafe { std::slice::from_raw_parts(cred.CredentialBlob, len) };
            Ok(Some(slice.to_vec()))
        }

        fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
            let target = target_name(service, account);
            let mut cred_ptr: *mut CREDENTIALW = std::ptr::null_mut();
            // SAFETY: `target` is null-terminated UTF-16.
            let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
            if ok == 0 {
                // SAFETY: reads calling thread's last Win32 error code.
                let err = unsafe { GetLastError() };
                if err == ERROR_NOT_FOUND {
                    return Ok(false);
                }
                return Err(format!(
                    "Windows Credential Manager check failed (error {err})"
                ));
            }
            let _guard = WinCredGuard(cred_ptr);
            Ok(true)
        }

        fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            if secret.len() > MAX_SECRET_BYTES {
                return Err("Credential exceeds safety size limit".to_string());
            }
            let mut target = target_name(service, account);
            let mut user = encode_wide(account);
            let mut blob = secret.to_vec();
            let blob_len = u32::try_from(blob.len())
                .map_err(|_| "Credential exceeds maximum size".to_string())?;

            // SAFETY: `CREDENTIALW` is a plain Win32 C struct that is valid when zero-initialized.
            let mut cred: CREDENTIALW = unsafe { std::mem::zeroed() };
            cred.Type = CRED_TYPE_GENERIC;
            cred.TargetName = target.as_mut_ptr();
            cred.CredentialBlobSize = blob_len;
            cred.CredentialBlob = blob.as_mut_ptr();
            cred.Persist = CRED_PERSIST_LOCAL_MACHINE;
            cred.UserName = user.as_mut_ptr();

            // SAFETY: all pointers inside `cred` remain valid for the duration of `CredWriteW`.
            let ok = unsafe { CredWriteW(&cred, 0) };
            blob.zeroize();
            if ok == 0 {
                // SAFETY: reads calling thread's last Win32 error code.
                let err = unsafe { GetLastError() };
                return Err(format!(
                    "Windows Credential Manager write failed (error {err})"
                ));
            }
            Ok(())
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), String> {
            let target = target_name(service, account);
            // SAFETY: `target` is null-terminated UTF-16.
            let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
            if ok == 0 {
                // SAFETY: reads calling thread's last Win32 error code.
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

    fn read_legacy_win(service: &str, account: &str) -> Result<Option<Zeroizing<String>>, String> {
        match WinCredStore.read(service, account)? {
            Some(bytes) => decode_and_validate_bytes(bytes),
            None => Ok(None),
        }
    }

    fn exists_legacy_win(service: &str, account: &str) -> Result<bool, String> {
        WinCredStore.exists(service, account)
    }

    fn delete_legacy_win(service: &str, account: &str) -> Result<(), String> {
        WinCredStore.delete(service, account)
    }

    pub(super) fn load_non_interactive(
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<String>>, String> {
        load_with_store(
            &WinCredStore,
            service,
            legacy_service_for(service),
            account,
            read_legacy_win,
            delete_legacy_win,
        )
    }

    pub(super) fn exists_non_interactive(service: &str, account: &str) -> Result<bool, String> {
        exists_with_store(
            &WinCredStore,
            service,
            legacy_service_for(service),
            account,
            exists_legacy_win,
        )
    }

    pub(super) fn save_secret(service: &str, account: &str, secret: &str) -> Result<(), String> {
        save_with_store(
            &WinCredStore,
            service,
            legacy_service_for(service),
            account,
            secret,
            delete_legacy_win,
        )
    }

    pub(super) fn delete_secret(service: &str, account: &str) -> Result<(), String> {
        delete_with_store(
            &WinCredStore,
            service,
            legacy_service_for(service),
            account,
            delete_legacy_win,
        )
    }
}

// ---------------------------------------------------------------------------
// Public crate API
// ---------------------------------------------------------------------------

/// Attempts a non-interactive read from the OS credential vault for `(service, account)`.
/// Automatically migrates legacy `com.gitpulse.desktop.*` items on first read.
/// Returns `Ok(None)` when absent or unavailable.
pub(crate) fn load_non_interactive(
    service: &str,
    account: &str,
) -> Result<Option<Zeroizing<String>>, String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    platform::load_non_interactive(service, account)
}

/// Returns whether a credential exists in the OS vault without returning the secret.
pub(crate) fn exists_non_interactive(service: &str, account: &str) -> Result<bool, String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    platform::exists_non_interactive(service, account)
}

/// Validates and saves a token in the OS credential vault, migrating/removing any legacy item.
pub(crate) fn save_secret(service: &str, account: &str, secret: &str) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    let _ = validate_forge_token(secret)?;
    platform::save_secret(service, account, secret)
}

/// Removes a token from both app-owned and legacy service names in the OS credential vault.
pub(crate) fn delete_secret(service: &str, account: &str) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    platform::delete_secret(service, account)
}

/// Returns non-secret credential presence and source (`keychain`, `env`, or `none`)
/// for an integration provider and optional account/host.
pub fn provider_credential_status(
    provider: IntegrationProvider,
    account: Option<&str>,
) -> Result<IntegrationCredentialStatus, String> {
    let resolved = resolve_account(provider, account)?;
    if exists_non_interactive(provider.service(), &resolved).unwrap_or(false) {
        return Ok(IntegrationCredentialStatus {
            provider,
            account: resolved,
            saved: true,
            source: CredentialSource::Keychain,
        });
    }
    for var in provider.env_vars() {
        if let Ok(val) = std::env::var(var) {
            let zeroized = Zeroizing::new(val);
            if validate_forge_token(&zeroized).is_ok() {
                return Ok(IntegrationCredentialStatus {
                    provider,
                    account: resolved,
                    saved: true,
                    source: CredentialSource::Env,
                });
            }
        }
    }
    Ok(IntegrationCredentialStatus {
        provider,
        account: resolved,
        saved: false,
        source: CredentialSource::None,
    })
}

/// Saves a token for `provider` and returns the updated non-secret status.
pub fn save_provider_token(
    provider: IntegrationProvider,
    account: Option<&str>,
    token: Zeroizing<String>,
) -> Result<IntegrationCredentialStatus, String> {
    let resolved = resolve_account(provider, account)?;
    save_secret(provider.service(), &resolved, &token)?;
    Ok(IntegrationCredentialStatus {
        provider,
        account: resolved,
        saved: true,
        source: CredentialSource::Keychain,
    })
}

/// Deletes the saved token for `provider` and returns the updated non-secret status.
pub fn delete_provider_token(
    provider: IntegrationProvider,
    account: Option<&str>,
) -> Result<IntegrationCredentialStatus, String> {
    let resolved = resolve_account(provider, account)?;
    delete_secret(provider.service(), &resolved)?;
    provider_credential_status(provider, Some(&resolved))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_service_and_legacy_names_are_distinct_for_all_five_integrations() {
        let providers = [
            IntegrationProvider::Gitlab,
            IntegrationProvider::Bitbucket,
            IntegrationProvider::Linear,
            IntegrationProvider::Jira,
            IntegrationProvider::Trello,
        ];
        for p in providers {
            assert!(
                p.service().starts_with("dev.vbcr.waylode."),
                "app-owned service must use dev.vbcr.waylode.* prefix: {}",
                p.service()
            );
            assert!(
                p.legacy_service().starts_with("com.gitpulse.desktop."),
                "legacy service must use com.gitpulse.desktop.* prefix: {}",
                p.legacy_service()
            );
            assert_ne!(p.service(), p.legacy_service());
            assert_eq!(legacy_service_for(p.service()), Some(p.legacy_service()));
            assert!(!p.env_vars().is_empty());
            assert!(!p.default_account().is_empty());
        }
    }

    #[test]
    fn validate_keychain_field_rejects_empty_oversized_and_control_chars() {
        assert!(validate_keychain_field("gitlab.com").is_ok());
        assert!(validate_keychain_field("").is_err());
        assert!(validate_keychain_field(&"a".repeat(257)).is_err());
        assert!(validate_keychain_field("bad\nfield").is_err());
        assert!(validate_keychain_field("bad\0field").is_err());
    }

    #[test]
    fn resolve_account_uses_default_when_missing_or_blank() {
        assert_eq!(
            resolve_account(IntegrationProvider::Gitlab, None).unwrap(),
            "gitlab.com"
        );
        assert_eq!(
            resolve_account(IntegrationProvider::Bitbucket, Some("  ")).unwrap(),
            "bitbucket.org"
        );
        assert_eq!(
            resolve_account(IntegrationProvider::Jira, Some(" acme.atlassian.net ")).unwrap(),
            "acme.atlassian.net"
        );
        assert!(resolve_account(IntegrationProvider::Linear, Some("bad\nkey")).is_err());
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn linux_secret_tool_stderr_classification_reports_missing_daemon() {
        assert!(platform::classify_secret_tool_stderr(
            b"secret-tool: Cannot autolaunch D-Bus without X11 $DISPLAY"
        )
        .is_some());
        assert!(platform::classify_secret_tool_stderr(
            b"secret-tool: The name org.freedesktop.secrets was not provided"
        )
        .is_some());
        assert!(platform::classify_secret_tool_stderr(b"").is_none());
    }

    #[cfg(unix)]
    mod mem_store_tests {
        use super::*;
        use crate::secitem::MemGenericPasswords;
        use std::sync::Mutex;

        #[test]
        fn mem_store_save_status_read_rotate_and_delete_round_trip() {
            let store = MemGenericPasswords::default();
            let service = IntegrationProvider::Gitlab.service();
            let legacy = Some(IntegrationProvider::Gitlab.legacy_service());
            let account = "gitlab.com";

            assert!(
                !exists_with_store(&store, service, legacy, account, |_, _| Ok(false)).unwrap()
            );

            save_with_store(
                &store,
                service,
                legacy,
                account,
                "glpat-initial-token",
                |_, _| Ok(()),
            )
            .unwrap();
            assert!(exists_with_store(&store, service, legacy, account, |_, _| Ok(false)).unwrap());

            let loaded = load_with_store(
                &store,
                service,
                legacy,
                account,
                |_, _| Ok(None),
                |_, _| Ok(()),
            )
            .unwrap()
            .expect("saved token should be readable");
            assert_eq!(loaded.as_str(), "glpat-initial-token");

            // Rotating deletes and re-adds (never updates in place).
            save_with_store(
                &store,
                service,
                legacy,
                account,
                "glpat-rotated-token",
                |_, _| Ok(()),
            )
            .unwrap();
            let rotated = load_with_store(
                &store,
                service,
                legacy,
                account,
                |_, _| Ok(None),
                |_, _| Ok(()),
            )
            .unwrap()
            .expect("rotated token should be readable");
            assert_eq!(rotated.as_str(), "glpat-rotated-token");

            let ops = store.ops();
            assert!(ops.contains(&format!("delete {service}")));
            assert!(ops.contains(&format!("add {service}")));

            delete_with_store(&store, service, legacy, account, |_, _| Ok(())).unwrap();
            assert!(
                !exists_with_store(&store, service, legacy, account, |_, _| Ok(false)).unwrap()
            );
            assert!(load_with_store(
                &store,
                service,
                legacy,
                account,
                |_, _| Ok(None),
                |_, _| Ok(()),
            )
            .unwrap()
            .is_none());
        }

        #[test]
        fn mem_store_migrates_legacy_item_once_on_first_read_and_deletes_legacy() {
            let store = MemGenericPasswords::default();
            let legacy_items: Mutex<Option<String>> =
                Mutex::new(Some("lin_api_legacy_secret_value".to_string()));
            let service = IntegrationProvider::Linear.service();
            let legacy = Some(IntegrationProvider::Linear.legacy_service());
            let account = "linear";

            // Status detects the legacy item before migration.
            let present = exists_with_store(&store, service, legacy, account, |svc, _| {
                assert_eq!(svc, LINEAR_LEGACY_SERVICE);
                Ok(legacy_items.lock().unwrap().is_some())
            })
            .unwrap();
            assert!(present);

            // First read migrates legacy -> app-owned item and deletes legacy.
            let secret = load_with_store(
                &store,
                service,
                legacy,
                account,
                |svc, _| {
                    assert_eq!(svc, LINEAR_LEGACY_SERVICE);
                    Ok(legacy_items.lock().unwrap().clone().map(Zeroizing::new))
                },
                |svc, _| {
                    assert_eq!(svc, LINEAR_LEGACY_SERVICE);
                    *legacy_items.lock().unwrap() = None;
                    Ok(())
                },
            )
            .unwrap()
            .expect("legacy token should be returned");

            assert_eq!(secret.as_str(), "lin_api_legacy_secret_value");
            assert_eq!(
                store.get(service, account).as_deref(),
                Some("lin_api_legacy_secret_value")
            );
            assert!(
                legacy_items.lock().unwrap().is_none(),
                "legacy item must be deleted after verified copy"
            );
        }

        #[test]
        fn mem_store_keeps_legacy_item_if_app_owned_add_fails() {
            let store = MemGenericPasswords::default();
            store
                .fail_add
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let legacy_items: Mutex<Option<String>> =
                Mutex::new(Some("jira_legacy_token_12345".to_string()));
            let service = IntegrationProvider::Jira.service();
            let legacy = Some(IntegrationProvider::Jira.legacy_service());
            let account = "acme.atlassian.net";

            let secret = load_with_store(
                &store,
                service,
                legacy,
                account,
                |_, _| Ok(legacy_items.lock().unwrap().clone().map(Zeroizing::new)),
                |_, _| {
                    *legacy_items.lock().unwrap() = None;
                    Ok(())
                },
            )
            .unwrap()
            .expect("legacy secret should still be returned when migration add fails");

            assert_eq!(secret.as_str(), "jira_legacy_token_12345");
            assert!(
                legacy_items.lock().unwrap().is_some(),
                "legacy item must not be deleted if migration copy failed"
            );
        }

        #[test]
        fn mem_store_rejects_invalid_tokens_before_touching_vault() {
            let store = MemGenericPasswords::default();
            let service = IntegrationProvider::Trello.service();
            let legacy = Some(IntegrationProvider::Trello.legacy_service());

            assert!(save_with_store(&store, service, legacy, "trello", "", |_, _| Ok(())).is_err());
            assert!(save_with_store(
                &store,
                service,
                legacy,
                "trello",
                "tok\nwith-newline",
                |_, _| Ok(())
            )
            .is_err());
            assert!(save_with_store(
                &store,
                service,
                legacy,
                "trello",
                &"x".repeat(513),
                |_, _| Ok(())
            )
            .is_err());
            assert!(store.ops().is_empty());
        }
    }
}
