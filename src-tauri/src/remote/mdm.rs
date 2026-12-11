//! Managed MDM relay policy and pinned organization trust-root loader.
//!
//! Enforces root-owned, non-writable enterprise policy directories using the
//! same ownership checks as `isolation::effective`:
//! - macOS: `/Library/Application Support/Waylode/managed/relay-policy.json`
//!   and `/Library/Managed Preferences/dev.vbcr.waylode.plist`
//! - Linux: `/etc/waylode/relay-policy.json`
//!
//! # Precedence and Fail-Closed Invariants
//!
//! 1. Managed MDM policy strictly overrides user-writable `tools.json`,
//!    `remote-control.json`, `WAYLODE_RELAY_URL`, `GITPULSE_RELAY_URL`,
//!    `WAYLODE_ORG_PUBKEY_HEX`, and proxy environment variables.
//! 2. Unreadable, symlinked, non-regular, oversized, non-root-owned, or
//!    malformed managed policy files return `Err(...)` and never silently
//!    fall back to user config or environment variables.

use crate::isolation::effective::{
    is_admin_owned_non_writable, managed_enterprise_dirs, verify_managed_paths_ownership,
};
use base64::Engine as _;
use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use url::Url;

/// Managed relay policy file name inside root-owned MDM directories.
pub const MANAGED_RELAY_POLICY_FILE: &str = "relay-policy.json";

/// macOS Managed Preferences plist path checked for enterprise policy keys.
pub const MACOS_MANAGED_PREFERENCES_PLIST: &str =
    "/Library/Managed Preferences/dev.vbcr.waylode.plist";

/// Environment variable for pinning the org Ed25519 verifying key when no MDM
/// policy pins it.
pub const WAYLODE_ORG_PUBKEY_HEX_ENV: &str = "WAYLODE_ORG_PUBKEY_HEX";

/// Fallback org trust root file name inside the Waylode config directory.
pub const ORG_TRUST_ROOT_FILE: &str = "org_trust_root.pub";

const MAX_MANAGED_POLICY_BYTES: u64 = 64 * 1024;
const MAX_TRUST_ROOT_FILE_BYTES: u64 = 4096;

/// Enterprise MDM-managed relay endpoint, PKI, proxy, and org trust-root policy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedRelayPolicy {
    /// Pinned relay endpoint (`https://...` or `wss://...`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    /// Pinned Enterprise organization Ed25519 verifying key (64-char hex or base64).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_pubkey_hex: Option<String>,
    /// Optional path to a PEM custom CA bundle appended to OS native roots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_ca_pem_path: Option<PathBuf>,
    /// Optional path to a PEM client certificate chain for mTLS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_cert_pem_path: Option<PathBuf>,
    /// Optional path to a PEM/PKCS#8 client private key for mTLS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_key_pem_path: Option<PathBuf>,
    /// Optional explicit corporate HTTP/HTTPS proxy URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub https_proxy: Option<String>,
    /// Optional system proxy opt-in/opt-out override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_system_proxy: Option<bool>,
}

impl ManagedRelayPolicy {
    /// Validates and normalizes all fields fail-closed.
    pub fn validate(&mut self, base_dir: Option<&Path>) -> Result<(), String> {
        self.relay_url = clean_opt_string(self.relay_url.take());
        self.org_pubkey_hex = clean_opt_string(self.org_pubkey_hex.take());
        self.https_proxy = clean_opt_string(self.https_proxy.take());

        if let Some(ref url) = self.relay_url {
            validate_managed_relay_url(url)?;
        }
        if let Some(ref key) = self.org_pubkey_hex {
            parse_ed25519_verifying_key(key)?;
        }
        if let Some(ref proxy) = self.https_proxy {
            validate_proxy_url(proxy)?;
        }

        if let Some(base) = base_dir {
            self.custom_ca_pem_path = self
                .custom_ca_pem_path
                .take()
                .map(|p| resolve_path(base, p));
            self.client_cert_pem_path = self
                .client_cert_pem_path
                .take()
                .map(|p| resolve_path(base, p));
            self.client_key_pem_path = self
                .client_key_pem_path
                .take()
                .map(|p| resolve_path(base, p));
        }

        if self.client_cert_pem_path.is_some() != self.client_key_pem_path.is_some() {
            return Err(
                "managed relay policy must set both client_cert_pem_path and client_key_pem_path for mTLS"
                    .to_string(),
            );
        }

        Ok(())
    }

    /// Returns the pinned relay URL normalized for HTTP/HTTPS callers (`wss://` -> `https://`).
    pub fn http_relay_url(&self) -> Option<String> {
        self.relay_url.as_deref().map(normalize_http_relay_url)
    }

    /// Returns the pinned relay URL normalized for WebSocket callers (`https://` -> `wss://`).
    pub fn ws_relay_url(&self) -> Option<String> {
        self.relay_url.as_deref().map(normalize_ws_relay_url)
    }

    /// Parses and returns the pinned org Ed25519 verifying key if present.
    pub fn pinned_org_verifying_key(&self) -> Result<Option<VerifyingKey>, String> {
        match self.org_pubkey_hex.as_deref() {
            Some(raw) => parse_ed25519_verifying_key(raw).map(Some),
            None => Ok(None),
        }
    }

    /// Returns true if the policy sets at least one field.
    pub fn is_empty(&self) -> bool {
        self.relay_url.is_none()
            && self.org_pubkey_hex.is_none()
            && self.custom_ca_pem_path.is_none()
            && self.client_cert_pem_path.is_none()
            && self.client_key_pem_path.is_none()
            && self.https_proxy.is_none()
            && self.use_system_proxy.is_none()
    }
}

fn clean_opt_string(opt: Option<String>) -> Option<String> {
    opt.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn resolve_path(base: &Path, path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

fn is_loopback_host(url: &Url) -> bool {
    matches!(
        url.host_str(),
        Some("127.0.0.1") | Some("localhost") | Some("[::1]") | Some("::1")
    )
}

fn validate_managed_relay_url(raw: &str) -> Result<(), String> {
    let parsed = Url::parse(raw).map_err(|_| "managed relay_url is not a valid URL".to_string())?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("managed relay_url must not carry credentials".to_string());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("managed relay_url must not carry a query or fragment".to_string());
    }
    if parsed.host_str().is_none() {
        return Err("managed relay_url must include a host".to_string());
    }
    match parsed.scheme() {
        "https" | "wss" => Ok(()),
        "http" | "ws" if is_loopback_host(&parsed) => Ok(()),
        _ => Err("managed relay_url must use https:// or wss://".to_string()),
    }
}

pub(crate) fn validate_proxy_url(raw: &str) -> Result<Url, String> {
    let parsed = Url::parse(raw).map_err(|_| "Proxy URL is not valid.".to_string())?;
    if !matches!(parsed.scheme(), "https" | "http") || parsed.host_str().is_none() {
        return Err("Proxy URL must use https:// or http:// with a host.".to_string());
    }
    Ok(parsed)
}

/// Normalizes a relay URL for HTTP/HTTPS callers (`wss://` -> `https://`,
/// loopback unencrypted WebSocket -> `http://`).
pub fn normalize_http_relay_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(mut parsed) = Url::parse(trimmed) {
        match parsed.scheme() {
            "wss" => {
                let _ = parsed.set_scheme("https");
                return parsed.to_string().trim_end_matches('/').to_string();
            }
            "ws" if is_loopback_host(&parsed) => {
                let _ = parsed.set_scheme("http");
                return parsed.to_string().trim_end_matches('/').to_string();
            }
            _ => {}
        }
    }
    trimmed.trim_end_matches('/').to_string()
}

/// Normalizes a relay URL for WebSocket callers (`https://` -> `wss://`,
/// loopback `http://` -> unencrypted WebSocket).
pub fn normalize_ws_relay_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(mut parsed) = Url::parse(trimmed) {
        match parsed.scheme() {
            "https" => {
                let _ = parsed.set_scheme("wss");
                return parsed.to_string().trim_end_matches('/').to_string();
            }
            "http" if is_loopback_host(&parsed) => {
                let _ = parsed.set_scheme("ws");
                return parsed.to_string().trim_end_matches('/').to_string();
            }
            _ => {}
        }
    }
    trimmed.trim_end_matches('/').to_string()
}

/// Parses an Ed25519 verifying key from 64-char hex or standard base64.
pub fn parse_ed25519_verifying_key(raw: &str) -> Result<VerifyingKey, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty org trust root key".into());
    }
    let bytes: [u8; 32] = if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut out = [0u8; 32];
        for i in 0..32 {
            out[i] = u8::from_str_radix(&trimmed[i * 2..i * 2 + 2], 16)
                .map_err(|e| format!("invalid hex byte at {i}: {e}"))?;
        }
        out
    } else {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(trimmed)
            .map_err(|e| {
                format!("org trust root key is neither 64-char hex nor valid base64: {e}")
            })?;
        decoded
            .try_into()
            .map_err(|_| "org trust root key must decode to exactly 32 bytes".to_string())?
    };
    VerifyingKey::from_bytes(&bytes).map_err(|e| format!("invalid Ed25519 verifying key: {e}"))
}

/// Reads a regular non-symlink file (`<= max_bytes`) using `O_NOFOLLOW` on Unix.
pub(crate) fn read_regular_file_bounded(
    path: &Path,
    max_bytes: u64,
    label: &str,
) -> Result<Option<Vec<u8>>, String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("stat {label} '{}': {e}", path.display())),
    };
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink {label} '{}'", path.display()));
    }
    if !meta.file_type().is_file() {
        return Err(format!(
            "{label} '{}' is not a regular file",
            path.display()
        ));
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "{label} '{}' exceeds {max_bytes} byte cap",
            path.display()
        ));
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("open {label} '{}': {e}", path.display()))?;
    let mut buf = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read {label} '{}': {e}", path.display()))?;
    if buf.len() as u64 > max_bytes {
        return Err(format!(
            "{label} '{}' exceeds {max_bytes} byte cap",
            path.display()
        ));
    }
    Ok(Some(buf))
}

/// Reads a regular non-symlink trust-root file (`<= 4 KiB`) using `O_NOFOLLOW` on Unix.
pub fn read_trust_root_file_safe(path: &Path) -> Result<Option<String>, String> {
    let Some(bytes) = read_regular_file_bounded(path, MAX_TRUST_ROOT_FILE_BYTES, "trust root")?
    else {
        return Ok(None);
    };
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| format!("trust root '{}' is not valid UTF-8", path.display()))
}

/// Loads and verifies `relay-policy.json` from a managed enterprise directory.
pub fn load_managed_relay_policy_from_dir(
    dir: &Path,
    require_admin_ownership: bool,
) -> Result<Option<ManagedRelayPolicy>, String> {
    load_managed_relay_policy_from_dir_with_check(
        dir,
        require_admin_ownership,
        is_admin_owned_non_writable,
    )
}

pub(crate) fn load_managed_relay_policy_from_dir_with_check<F>(
    dir: &Path,
    require_admin_ownership: bool,
    ownership_check: F,
) -> Result<Option<ManagedRelayPolicy>, String>
where
    F: Fn(&Path) -> Result<bool, String>,
{
    let policy_path = dir.join(MANAGED_RELAY_POLICY_FILE);
    match std::fs::symlink_metadata(&policy_path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "failed to stat managed relay policy '{}': {e}",
                policy_path.display()
            ));
        }
    }

    if require_admin_ownership {
        verify_managed_paths_ownership(dir, &[policy_path.as_path()], &ownership_check)?;
    }

    let Some(bytes) = read_regular_file_bounded(
        &policy_path,
        MAX_MANAGED_POLICY_BYTES,
        "managed relay policy",
    )?
    else {
        return Ok(None);
    };

    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Err(format!(
            "managed relay policy '{}' is empty",
            policy_path.display()
        ));
    }

    let mut policy: ManagedRelayPolicy = serde_json::from_slice(&bytes).map_err(|e| {
        format!(
            "malformed managed relay policy '{}': {e}",
            policy_path.display()
        )
    })?;
    policy.validate(Some(dir))?;

    if require_admin_ownership {
        verify_managed_credentials_ownership(&policy, &ownership_check)?;
    }

    Ok(Some(policy))
}

fn verify_managed_credentials_ownership<F>(
    policy: &ManagedRelayPolicy,
    ownership_check: &F,
) -> Result<(), String>
where
    F: Fn(&Path) -> Result<bool, String>,
{
    for pem_path in [
        policy.custom_ca_pem_path.as_deref(),
        policy.client_cert_pem_path.as_deref(),
        policy.client_key_pem_path.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(parent) = pem_path.parent() {
            if !ownership_check(parent)? {
                return Err(format!(
                    "managed relay credential dir '{}' is not root-owned/non-writable",
                    parent.display()
                ));
            }
        }
        if !ownership_check(pem_path)? {
            return Err(format!(
                "managed relay credential '{}' is not root-owned/non-writable",
                pem_path.display()
            ));
        }
    }
    Ok(())
}

fn extract_plist_string(raw: &str, key: &str) -> Option<String> {
    let key_marker = format!("<key>{key}</key>");
    let after_key = raw.split_once(&key_marker)?.1;
    let after_open = after_key.split_once("<string>")?.1;
    let value = after_open.split_once("</string>")?.0.trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn extract_plist_bool(raw: &str, key: &str) -> Option<bool> {
    let key_marker = format!("<key>{key}</key>");
    let after_key = raw.split_once(&key_marker)?.1.trim_start();
    if after_key.starts_with("<true/>") {
        Some(true)
    } else if after_key.starts_with("<false/>") {
        Some(false)
    } else {
        None
    }
}

/// Parses managed relay policy fields from a macOS XML Managed Preferences plist.
pub fn load_managed_relay_policy_from_plist(
    path: &Path,
    require_admin_ownership: bool,
) -> Result<Option<ManagedRelayPolicy>, String> {
    load_managed_relay_policy_from_plist_with_check(
        path,
        require_admin_ownership,
        is_admin_owned_non_writable,
    )
}

pub(crate) fn load_managed_relay_policy_from_plist_with_check<F>(
    path: &Path,
    require_admin_ownership: bool,
    ownership_check: F,
) -> Result<Option<ManagedRelayPolicy>, String>
where
    F: Fn(&Path) -> Result<bool, String>,
{
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "failed to stat managed plist '{}': {e}",
                path.display()
            ));
        }
    }

    if require_admin_ownership {
        if let Some(parent) = path.parent() {
            if !ownership_check(parent)? {
                return Err(format!(
                    "managed preferences dir '{}' is not root-owned/non-writable",
                    parent.display()
                ));
            }
        }
        if !ownership_check(path)? {
            return Err(format!(
                "managed plist '{}' is not root-owned/non-writable",
                path.display()
            ));
        }
    }

    let Some(bytes) =
        read_regular_file_bounded(path, MAX_MANAGED_POLICY_BYTES, "managed preferences plist")?
    else {
        return Ok(None);
    };
    let raw = String::from_utf8(bytes)
        .map_err(|_| format!("managed plist '{}' is not valid UTF-8 XML", path.display()))?;
    if !raw.contains("<plist") {
        return Err(format!(
            "managed plist '{}' is not a valid XML plist",
            path.display()
        ));
    }

    let mut policy = ManagedRelayPolicy {
        relay_url: extract_plist_string(&raw, "RelayUrl"),
        org_pubkey_hex: extract_plist_string(&raw, "OrgTrustRootPubkeyHex"),
        custom_ca_pem_path: extract_plist_string(&raw, "CustomCaPemPath").map(PathBuf::from),
        client_cert_pem_path: extract_plist_string(&raw, "ClientCertPemPath").map(PathBuf::from),
        client_key_pem_path: extract_plist_string(&raw, "ClientKeyPemPath").map(PathBuf::from),
        https_proxy: extract_plist_string(&raw, "HttpsProxy"),
        use_system_proxy: extract_plist_bool(&raw, "UseSystemProxy"),
    };
    if policy.is_empty() {
        return Ok(None);
    }
    policy.validate(None)?;
    if require_admin_ownership {
        verify_managed_credentials_ownership(&policy, &ownership_check)?;
    }
    Ok(Some(policy))
}

#[cfg(test)]
mod test_override {
    use super::ManagedRelayPolicy;
    use std::cell::RefCell;

    thread_local! {
        static OVERRIDE: RefCell<Option<Result<Option<ManagedRelayPolicy>, String>>> =
            const { RefCell::new(None) };
    }

    pub(crate) fn current() -> Option<Result<Option<ManagedRelayPolicy>, String>> {
        OVERRIDE.with(|cell| cell.borrow().clone())
    }

    pub struct ManagedPolicyTestGuard {
        prev: Option<Result<Option<ManagedRelayPolicy>, String>>,
    }

    impl Drop for ManagedPolicyTestGuard {
        fn drop(&mut self) {
            OVERRIDE.with(|cell| {
                *cell.borrow_mut() = self.prev.take();
            });
        }
    }

    pub fn set_test_managed_relay_policy(
        value: Result<Option<ManagedRelayPolicy>, String>,
    ) -> ManagedPolicyTestGuard {
        let prev = OVERRIDE.with(|cell| cell.borrow_mut().replace(value));
        ManagedPolicyTestGuard { prev }
    }
}

#[cfg(test)]
pub use test_override::{set_test_managed_relay_policy, ManagedPolicyTestGuard};

/// Loads the active root-owned MDM managed relay policy from the OS enterprise
/// directories (`/Library/Application Support/Waylode/managed` on macOS,
/// `/etc/waylode` on Linux) and macOS Managed Preferences plist.
pub fn load_managed_relay_policy() -> Result<Option<ManagedRelayPolicy>, String> {
    #[cfg(test)]
    if let Some(overridden) = test_override::current() {
        return overridden;
    }

    for dir in managed_enterprise_dirs() {
        if let Some(policy) = load_managed_relay_policy_from_dir(&dir, true)? {
            return Ok(Some(policy));
        }
    }

    #[cfg(target_os = "macos")]
    {
        let plist_path = Path::new(MACOS_MANAGED_PREFERENCES_PLIST);
        if let Some(policy) = load_managed_relay_policy_from_plist(plist_path, true)? {
            return Ok(Some(policy));
        }
    }

    Ok(None)
}

/// Loads the pinned Enterprise organization Ed25519 verifying key with strict
/// MDM precedence:
/// 1. Root-owned MDM managed policy (`relay-policy.json` or macOS Managed Preferences plist).
/// 2. `WAYLODE_ORG_PUBKEY_HEX` environment variable.
/// 3. `<config_dir>/org_trust_root.pub` or `~/.config/waylode/org_trust_root.pub`.
pub fn load_pinned_org_key(config_dir: &Path) -> Option<VerifyingKey> {
    let mdm_policy = match load_managed_relay_policy() {
        Ok(policy) => policy,
        Err(err) => {
            log::error!(
                target: "wayloded",
                "managed relay policy failed validation: {err}; failing closed for pinned org key"
            );
            return None;
        }
    };
    load_pinned_org_key_with_policy(config_dir, mdm_policy.as_ref())
}

/// Same as [`load_pinned_org_key`] with an explicit managed policy (for deterministic tests).
pub fn load_pinned_org_key_with_policy(
    config_dir: &Path,
    managed_policy: Option<&ManagedRelayPolicy>,
) -> Option<VerifyingKey> {
    load_pinned_org_key_with_policy_and_check(
        config_dir,
        managed_policy,
        is_admin_owned_non_writable,
    )
}

pub(crate) fn load_pinned_org_key_with_policy_and_check<F>(
    config_dir: &Path,
    managed_policy: Option<&ManagedRelayPolicy>,
    ownership_check: F,
) -> Option<VerifyingKey>
where
    F: Fn(&Path) -> Result<bool, String>,
{
    if let Some(policy) = managed_policy {
        match policy.pinned_org_verifying_key() {
            Ok(Some(vk)) => return Some(vk),
            Ok(None) => {}
            Err(err) => {
                log::error!(
                    target: "wayloded",
                    "invalid managed org_pubkey_hex: {err}; failing closed"
                );
                return None;
            }
        }
    }

    if let Ok(env_val) = std::env::var(WAYLODE_ORG_PUBKEY_HEX_ENV) {
        let trimmed = env_val.trim();
        if !trimmed.is_empty() {
            return match parse_ed25519_verifying_key(trimmed) {
                Ok(vk) => Some(vk),
                Err(err) => {
                    log::error!(
                        target: "wayloded",
                        "invalid {WAYLODE_ORG_PUBKEY_HEX_ENV}: {err}; failing closed"
                    );
                    None
                }
            };
        }
    }

    let mut candidates = vec![config_dir.join(ORG_TRUST_ROOT_FILE)];
    if let Some(user_cfg) = crate::tool_config::default_config_dir() {
        let user_path = user_cfg.join(ORG_TRUST_ROOT_FILE);
        if !candidates.contains(&user_path) {
            candidates.push(user_path);
        }
    }

    for candidate in candidates {
        match std::fs::symlink_metadata(&candidate) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                log::error!(
                    target: "wayloded",
                    "refused org trust root '{}': stat failed: {err}",
                    candidate.display()
                );
                return None;
            }
        }
        let parent_ok = candidate
            .parent()
            .map(&ownership_check)
            .transpose()
            .unwrap_or(Some(false))
            .unwrap_or(false);
        let file_ok = ownership_check(&candidate).unwrap_or(false);
        if !parent_ok || !file_ok {
            log::error!(
                target: "wayloded",
                "refused org trust root '{}': file or parent directory is not root-owned/non-writable",
                candidate.display()
            );
            return None;
        }
        match read_trust_root_file_safe(&candidate) {
            Ok(Some(raw)) => {
                return match parse_ed25519_verifying_key(&raw) {
                    Ok(vk) => Some(vk),
                    Err(err) => {
                        log::error!(
                            target: "wayloded",
                            "invalid org trust root {}: {err}; failing closed",
                            candidate.display()
                        );
                        None
                    }
                };
            }
            Ok(None) => continue,
            Err(err) => {
                log::error!(target: "wayloded", "refused org trust root: {err}");
                return None;
            }
        }
    }

    None
}
