//! Configuration, tier gating, Enterprise BYOC policy bundles, single-owner
//! relay lock (`wayloded-relay.lock`), Data Protection Keychain probe, and
//! dynamic trusted-workspace discovery for `wayloded --relay`.
//!
//! # Hard Free/Local Invariant
//!
//! On the `free` tier, or whenever `remote_control_enabled` is `false`,
//! `wayloded --relay` MUST refuse and exit with [`EXIT_CODE_FREE_OR_DISABLED`]
//! (`4`) **before** opening any Unix socket or network connection.

use crate::daemon_lock::{self, Acquire, Owner};
use crate::isolation::effective::{
    is_admin_owned_non_writable, managed_enterprise_dirs, verify_managed_paths_ownership,
};
use crate::remote::transport::{parse_ca_bundle_pem, validate_proxy_url, RelayTransportPolicy};
use crate::repository_trust;
use crate::workspace_registry;
use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Exit code emitted by `wayloded --relay` when tier is `free` or remote
/// control opt-in is disabled. Guaranteed before opening any socket/network.
pub const EXIT_CODE_FREE_OR_DISABLED: i32 = 4;

/// Dedicated single-owner lock for `wayloded --relay`, distinct from
/// `wayloded.lock` so attribution catch-up and relay hosting never collide.
pub const RELAY_LOCK_FILE: &str = "wayloded-relay.lock";

/// Default cloud relay WebSocket URL for `pro` and `team` tiers.
pub const DEFAULT_CLOUD_RELAY_URL: &str = "wss://relay.waylode.dev";

/// Legacy GitPulse cloud relay WebSocket URL accepted for backwards compatibility.
pub const LEGACY_CLOUD_RELAY_URL: &str = "wss://relay.gitpulse.dev";

/// Default macOS Data Protection Keychain Access Group shared between
/// Waylode Desktop and `wayloded --relay` in notarized builds.
pub const DEFAULT_KEYCHAIN_ACCESS_GROUP: &str = "dev.vbcr.waylode.shared";

/// Legacy GitPulse macOS Keychain Access Group checked as read fallback.
pub const LEGACY_KEYCHAIN_ACCESS_GROUP: &str = "com.gitpulse.desktop.shared";

pub(crate) fn is_default_cloud_relay_url(raw: &str) -> bool {
    let trimmed = raw.trim().trim_end_matches('/');
    trimmed == DEFAULT_CLOUD_RELAY_URL || trimmed == LEGACY_CLOUD_RELAY_URL
}

/// Persisted config file name inside the Waylode config directory.
pub const REMOTE_CONFIG_FILE: &str = "remote-control.json";

/// Persisted state file observed by hooks/Desktop so active holds release to
/// native prompts immediately on downgrade, WS close `4003`, revocation
/// staleness, or keychain lock.
pub const REMOTE_APPROVAL_STATE_FILE: &str = "remote-approval.state";

/// Environment variable carrying a 32-byte Ed25519 Enterprise org trust-root
/// verifying key as 64 hex chars or base64. Ignored whenever an MDM key is pinned.
pub const WAYLODE_ORG_PUBKEY_HEX_ENV: &str = "WAYLODE_ORG_PUBKEY_HEX";

/// File name for an Enterprise org trust-root Ed25519 public key.
pub const ORG_TRUST_ROOT_FILE: &str = "org_trust_root.pub";

/// File name for a managed Enterprise signed policy bundle inside
/// `/Library/Application Support/Waylode/managed` or `/etc/waylode`.
pub const MANAGED_ORG_POLICY_BUNDLE_FILE: &str = "org-policy-bundle.json";

/// macOS MDM Managed Preferences plist path checked before user/env overrides.
pub const MACOS_MDM_PLIST_PATH: &str = "/Library/Managed Preferences/dev.vbcr.waylode.plist";

pub const ORG_POLICY_BUNDLE_VERSION_V1: u32 = 1;
pub const ORG_POLICY_BUNDLE_VERSION_V2: u32 = 2;

const ORG_BUNDLE_DOMAIN_V1: &[u8] = b"gitpulse-enterprise-policy/v1\0";
const ORG_BUNDLE_DOMAIN_V2: &[u8] = b"waylode-enterprise-policy/v2\0";
const CLOCK_SKEW_SECS: i64 = 300;
const MAX_ORG_BUNDLE_TTL_SECS: i64 = 365 * 24 * 3600;
const MAX_TRUST_ROOT_FILE_BYTES: u64 = 4096;

/// Wire tier identifiers matching `gitpulse-relay`'s `internal/entitlements`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    #[default]
    Free,
    Pro,
    Team,
    Enterprise,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Free => "free",
            Tier::Pro => "pro",
            Tier::Team => "team",
            Tier::Enterprise => "enterprise",
        }
    }

    pub fn allows_remote_control(self) -> bool {
        matches!(self, Tier::Pro | Tier::Team | Tier::Enterprise)
    }
}

/// Enterprise policy governing remote approvals (Opus R9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RemoteApprovalPolicy {
    /// Standard hardware P-256 approval signature required (Opus R2).
    Allow,
    /// Requires fresh step-up biometric hardware P-256 signature on every action.
    #[default]
    StepUp,
    /// All remote approvals are refused; host stays observe-only for approvals.
    Deny,
}

fn default_org_policy_bundle_version() -> u32 {
    ORG_POLICY_BUNDLE_VERSION_V1
}

/// Parameters for signing an [`OrgPolicyBundle`] v2 payload with PKI, mTLS,
/// proxy, and relay endpoint locking settings.
#[derive(Debug, Clone)]
pub struct OrgPolicyBundleV2Params {
    pub org_id: String,
    pub relay_url: Option<String>,
    pub remote_approval: RemoteApprovalPolicy,
    pub allow_pty_input: bool,
    pub ca_bundle_pem: Option<String>,
    pub require_mtls: bool,
    pub proxy_url: Option<String>,
    pub lock_relay_url: bool,
    pub issued_at: i64,
    pub expires_at: i64,
    pub key_id: String,
}

/// Offline org-signed Enterprise license and policy bundle (Opus R9).
///
/// Verified against a pinned org Ed25519 verifying key from a non-agent-writable
/// trust root (MDM / root-owned managed directory), never from an
/// agent-writable user file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrgPolicyBundle {
    #[serde(default = "default_org_policy_bundle_version")]
    pub version: u32,
    pub org_id: String,
    pub tier: Tier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    pub remote_approval: RemoteApprovalPolicy,
    #[serde(default)]
    pub allow_pty_input: bool,
    /// Optional custom enterprise CA bundle in PEM format (v2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_bundle_pem: Option<String>,
    /// Mandatory client mTLS authentication across all relay transports (v2).
    #[serde(default)]
    pub require_mtls: bool,
    /// Optional corporate HTTP/HTTPS CONNECT proxy URL (v2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_url: Option<String>,
    /// Locks all relay traffic to `relay_url` and forbids local overrides (v2).
    #[serde(default)]
    pub lock_relay_url: bool,
    /// Unix seconds.
    pub issued_at: i64,
    /// Unix seconds.
    pub expires_at: i64,
    pub key_id: String,
    /// Base64-encoded 64-byte Ed25519 signature over canonical bundle payload.
    pub sig_ed25519_b64: String,
}

impl OrgPolicyBundle {
    /// Extracts the transport policy carried by this bundle.
    pub fn transport_policy(&self) -> RelayTransportPolicy {
        RelayTransportPolicy {
            ca_bundle_pem: self
                .ca_bundle_pem
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            require_mtls: self.require_mtls,
            proxy_url: self
                .proxy_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            lock_relay_url: self.lock_relay_url,
        }
    }

    /// Canonical domain-separated bytes signed by the organization's Ed25519 key.
    pub fn signing_bytes(&self) -> Vec<u8> {
        let relay = self.relay_url.as_deref().unwrap_or("");
        let policy = match self.remote_approval {
            RemoteApprovalPolicy::Allow => "allow",
            RemoteApprovalPolicy::StepUp => "step_up",
            RemoteApprovalPolicy::Deny => "deny",
        };
        if self.version >= ORG_POLICY_BUNDLE_VERSION_V2 {
            let ca_sha256 = self
                .ca_bundle_pem
                .as_deref()
                .map(|pem| {
                    let digest = Sha256::digest(pem.as_bytes());
                    let mut hex = String::with_capacity(64);
                    for b in digest {
                        use std::fmt::Write as _;
                        let _ = write!(&mut hex, "{b:02x}");
                    }
                    hex
                })
                .unwrap_or_default();
            let proxy = self.proxy_url.as_deref().unwrap_or("");
            let mut hasher = Sha256::new();
            hasher.update(ORG_BUNDLE_DOMAIN_V2);
            let canonical = format!(
                "version={}\norg_id={}\ntier={}\nrelay_url={}\nremote_approval={}\nallow_pty_input={}\nca_bundle_sha256={}\nrequire_mtls={}\nproxy_url={}\nlock_relay_url={}\nissued_at={}\nexpires_at={}\nkey_id={}\n",
                self.version,
                self.org_id,
                self.tier.as_str(),
                relay,
                policy,
                self.allow_pty_input,
                ca_sha256,
                self.require_mtls,
                proxy,
                self.lock_relay_url,
                self.issued_at,
                self.expires_at,
                self.key_id,
            );
            hasher.update(canonical.as_bytes());
            let mut out = Vec::with_capacity(ORG_BUNDLE_DOMAIN_V2.len() + 32);
            out.extend_from_slice(ORG_BUNDLE_DOMAIN_V2);
            out.extend_from_slice(&hasher.finalize());
            return out;
        }

        let mut hasher = Sha256::new();
        hasher.update(ORG_BUNDLE_DOMAIN_V1);
        let canonical = format!(
            "org_id={}\ntier={}\nrelay_url={}\nremote_approval={}\nallow_pty_input={}\nissued_at={}\nexpires_at={}\nkey_id={}\n",
            self.org_id,
            self.tier.as_str(),
            relay,
            policy,
            self.allow_pty_input,
            self.issued_at,
            self.expires_at,
            self.key_id,
        );
        hasher.update(canonical.as_bytes());
        let mut out = Vec::with_capacity(ORG_BUNDLE_DOMAIN_V1.len() + 32);
        out.extend_from_slice(ORG_BUNDLE_DOMAIN_V1);
        out.extend_from_slice(&hasher.finalize());
        out
    }

    /// Creates and signs a v1 offline Enterprise policy bundle (preserved for
    /// backwards compatibility during v1 -> v2 migration).
    #[allow(clippy::too_many_arguments)]
    pub fn sign(
        signing_key: &SigningKey,
        org_id: impl Into<String>,
        relay_url: Option<String>,
        remote_approval: RemoteApprovalPolicy,
        allow_pty_input: bool,
        issued_at: i64,
        expires_at: i64,
        key_id: impl Into<String>,
    ) -> Self {
        let mut bundle = Self {
            version: ORG_POLICY_BUNDLE_VERSION_V1,
            org_id: org_id.into(),
            tier: Tier::Enterprise,
            relay_url,
            remote_approval,
            allow_pty_input,
            ca_bundle_pem: None,
            require_mtls: false,
            proxy_url: None,
            lock_relay_url: false,
            issued_at,
            expires_at,
            key_id: key_id.into(),
            sig_ed25519_b64: String::new(),
        };
        let sig = signing_key.sign(&bundle.signing_bytes());
        bundle.sig_ed25519_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
        bundle
    }

    /// Creates and signs a v2 offline Enterprise policy bundle covering PKI,
    /// mTLS, proxy, and relay endpoint lock fields under `waylode-enterprise-policy/v2\0`.
    pub fn sign_v2(signing_key: &SigningKey, params: OrgPolicyBundleV2Params) -> Self {
        let mut bundle = Self {
            version: ORG_POLICY_BUNDLE_VERSION_V2,
            org_id: params.org_id,
            tier: Tier::Enterprise,
            relay_url: params.relay_url,
            remote_approval: params.remote_approval,
            allow_pty_input: params.allow_pty_input,
            ca_bundle_pem: params.ca_bundle_pem,
            require_mtls: params.require_mtls,
            proxy_url: params.proxy_url,
            lock_relay_url: params.lock_relay_url,
            issued_at: params.issued_at,
            expires_at: params.expires_at,
            key_id: params.key_id,
            sig_ed25519_b64: String::new(),
        };
        let sig = signing_key.sign(&bundle.signing_bytes());
        bundle.sig_ed25519_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
        bundle
    }

    /// Verifies signature, version, tier, time window, PKI/proxy sanity, and
    /// field invariants against a pinned organization Ed25519 verifying key.
    pub fn verify(&self, pinned_org_key: &VerifyingKey, now_secs: i64) -> Result<(), String> {
        if self.version != ORG_POLICY_BUNDLE_VERSION_V1
            && self.version != ORG_POLICY_BUNDLE_VERSION_V2
        {
            return Err(format!(
                "unsupported enterprise policy bundle version {}",
                self.version
            ));
        }
        if self.version == ORG_POLICY_BUNDLE_VERSION_V1
            && (self.ca_bundle_pem.is_some()
                || self.require_mtls
                || self.proxy_url.is_some()
                || self.lock_relay_url)
        {
            return Err(
                "enterprise policy bundle v1 cannot carry unsigned v2 PKI/proxy/lock fields".into(),
            );
        }
        if self.org_id.trim().is_empty() || self.org_id.len() > 128 {
            return Err("enterprise policy bundle has invalid org_id".into());
        }
        if self.tier != Tier::Enterprise {
            return Err(format!(
                "enterprise policy bundle tier must be 'enterprise', got '{}'",
                self.tier.as_str()
            ));
        }
        if self.expires_at <= self.issued_at {
            return Err("enterprise policy bundle expires_at must be after issued_at".into());
        }
        if self.expires_at - self.issued_at > MAX_ORG_BUNDLE_TTL_SECS {
            return Err("enterprise policy bundle lifetime exceeds maximum 365-day ceiling".into());
        }
        if self.issued_at > now_secs + CLOCK_SKEW_SECS {
            return Err("enterprise policy bundle issued_at is in the future".into());
        }
        if now_secs >= self.expires_at {
            return Err(
                "enterprise policy bundle is expired; refresh the signed policy bundle from your administrator"
                    .into(),
            );
        }
        if let Some(ca_pem) = self.ca_bundle_pem.as_deref() {
            let _ = parse_ca_bundle_pem(ca_pem)?;
        }
        if let Some(proxy) = self.proxy_url.as_deref() {
            let _ = validate_proxy_url(proxy)?;
        }
        if self.lock_relay_url
            && self
                .relay_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
        {
            return Err(
                "enterprise policy bundle sets lock_relay_url=true without a non-empty relay_url"
                    .into(),
            );
        }
        let sig_bytes = base64::engine::general_purpose::STANDARD
            .decode(self.sig_ed25519_b64.trim())
            .map_err(|e| format!("enterprise policy bundle signature is not valid base64: {e}"))?;
        let sig_arr: [u8; 64] = sig_bytes.try_into().map_err(|_| {
            "enterprise policy bundle signature must be exactly 64 bytes".to_string()
        })?;
        let signature = Signature::from_bytes(&sig_arr);
        pinned_org_key
            .verify_strict(&self.signing_bytes(), &signature)
            .map_err(|_| "enterprise policy bundle signature verification failed".to_string())?;
        Ok(())
    }
}

/// Provenance of a pinned Enterprise organization Ed25519 verifying key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinnedOrgKeySource {
    MdmPlist(PathBuf),
    ManagedDir(PathBuf),
    EnvVar,
    UserConfig(PathBuf),
}

/// Pinned Enterprise organization Ed25519 verifying key and its trust source.
#[derive(Debug, Clone)]
pub struct PinnedOrgKey {
    pub key: VerifyingKey,
    pub source: PinnedOrgKeySource,
    pub managed_dir: Option<PathBuf>,
}

impl PinnedOrgKey {
    pub fn is_mdm_pinned(&self) -> bool {
        matches!(
            self.source,
            PinnedOrgKeySource::MdmPlist(_) | PinnedOrgKeySource::ManagedDir(_)
        )
    }
}

/// Verified enterprise policy resolved from a signed [`OrgPolicyBundle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedOrgPolicy {
    pub org_id: String,
    pub bundle_version: u32,
    pub relay_url: Option<String>,
    pub remote_approval: RemoteApprovalPolicy,
    pub allow_pty_input: bool,
    pub transport_policy: RelayTransportPolicy,
    pub mdm_enforced: bool,
}

/// Outcome of resolving managed (MDM-pinned) enterprise policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagedOrgPolicyResolution {
    NotManaged,
    Verified(VerifiedOrgPolicy),
    MdmPinnedInvalid(String),
}

/// Parses a 32-byte Ed25519 verifying key from 64-char hex or standard base64 text.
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

fn read_regular_file_bounded(path: &Path, max_bytes: u64) -> Result<Option<String>, String> {
    use std::io::Read as _;
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("stat {}: {e}", path.display())),
    };
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink {}", path.display()));
    }
    if !meta.file_type().is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > max_bytes {
        return Err(format!("{} exceeds {} bytes", path.display(), max_bytes));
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
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut buf = String::new();
    file.take(max_bytes + 1)
        .read_to_string(&mut buf)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    if buf.len() as u64 > max_bytes {
        return Err(format!("{} exceeds {} bytes", path.display(), max_bytes));
    }
    Ok(Some(buf))
}

fn extract_mdm_plist_org_key(raw: &str) -> Option<String> {
    let key_marker = "<key>OrgTrustRootPubkeyHex</key>";
    let after_key = raw.split_once(key_marker)?.1;
    let after_open = after_key.split_once("<string>")?.1;
    let value = after_open.split_once("</string>")?.0.trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// Loads the pinned Enterprise organization Ed25519 verifying key with strict
/// MDM-first precedence (ignoring `WAYLODE_ORG_PUBKEY_HEX` whenever an MDM key
/// is present).
pub fn load_pinned_org_key(config_dir: Option<&Path>) -> Result<Option<PinnedOrgKey>, String> {
    #[cfg(target_os = "macos")]
    let mdm_plist = Some(Path::new(MACOS_MDM_PLIST_PATH));
    #[cfg(not(target_os = "macos"))]
    let mdm_plist: Option<&Path> = None;

    let managed_dirs = managed_enterprise_dirs();
    load_pinned_org_key_from_sources(config_dir, mdm_plist, &managed_dirs, true)
}

/// Path-injectable variant of [`load_pinned_org_key`] for unit and security tests.
pub fn load_pinned_org_key_from_sources(
    config_dir: Option<&Path>,
    mdm_plist_path: Option<&Path>,
    managed_dirs: &[PathBuf],
    require_admin_ownership: bool,
) -> Result<Option<PinnedOrgKey>, String> {
    if let Some(plist_path) = mdm_plist_path {
        if std::fs::symlink_metadata(plist_path).is_ok() {
            if require_admin_ownership {
                if let Some(parent) = plist_path.parent() {
                    verify_managed_paths_ownership(
                        parent,
                        &[plist_path],
                        is_admin_owned_non_writable,
                    )?;
                }
            }
            if let Some(raw) = read_regular_file_bounded(plist_path, MAX_TRUST_ROOT_FILE_BYTES)? {
                if let Some(raw_key) = extract_mdm_plist_org_key(&raw) {
                    let key = parse_ed25519_verifying_key(&raw_key).map_err(|e| {
                        format!(
                            "invalid OrgTrustRootPubkeyHex in MDM plist {}: {e}",
                            plist_path.display()
                        )
                    })?;
                    return Ok(Some(PinnedOrgKey {
                        key,
                        source: PinnedOrgKeySource::MdmPlist(plist_path.to_path_buf()),
                        managed_dir: managed_dirs.first().cloned(),
                    }));
                }
            }
        }
    }

    for dir in managed_dirs {
        let pubkey_path = dir.join(ORG_TRUST_ROOT_FILE);
        if std::fs::symlink_metadata(&pubkey_path).is_err() {
            continue;
        }
        if require_admin_ownership {
            verify_managed_paths_ownership(dir, &[&pubkey_path], is_admin_owned_non_writable)?;
        }
        let Some(raw) = read_regular_file_bounded(&pubkey_path, MAX_TRUST_ROOT_FILE_BYTES)? else {
            continue;
        };
        let key = parse_ed25519_verifying_key(&raw).map_err(|e| {
            format!(
                "invalid managed org trust root {}: {e}",
                pubkey_path.display()
            )
        })?;
        return Ok(Some(PinnedOrgKey {
            key,
            source: PinnedOrgKeySource::ManagedDir(pubkey_path),
            managed_dir: Some(dir.clone()),
        }));
    }

    if let Ok(env_val) = std::env::var(WAYLODE_ORG_PUBKEY_HEX_ENV) {
        let trimmed = env_val.trim();
        if !trimmed.is_empty() {
            let key = parse_ed25519_verifying_key(trimmed)
                .map_err(|e| format!("invalid {WAYLODE_ORG_PUBKEY_HEX_ENV}: {e}"))?;
            return Ok(Some(PinnedOrgKey {
                key,
                source: PinnedOrgKeySource::EnvVar,
                managed_dir: None,
            }));
        }
    }

    let mut candidates = Vec::new();
    if let Some(dir) = config_dir {
        candidates.push(dir.join(ORG_TRUST_ROOT_FILE));
    }
    if let Some(user_cfg) = crate::tool_config::default_config_dir() {
        let user_path = user_cfg.join(ORG_TRUST_ROOT_FILE);
        if !candidates.contains(&user_path) {
            candidates.push(user_path);
        }
    }
    for candidate in candidates {
        match read_regular_file_bounded(&candidate, MAX_TRUST_ROOT_FILE_BYTES)? {
            Some(raw) => {
                let key = parse_ed25519_verifying_key(&raw)
                    .map_err(|e| format!("invalid org trust root {}: {e}", candidate.display()))?;
                return Ok(Some(PinnedOrgKey {
                    key,
                    source: PinnedOrgKeySource::UserConfig(candidate),
                    managed_dir: None,
                }));
            }
            None => continue,
        }
    }

    Ok(None)
}

/// Resolves MDM-pinned enterprise policy from the platform's managed locations.
pub fn resolve_managed_org_policy(
    config_dir: Option<&Path>,
    now_secs: i64,
) -> ManagedOrgPolicyResolution {
    #[cfg(target_os = "macos")]
    let mdm_plist = Some(Path::new(MACOS_MDM_PLIST_PATH));
    #[cfg(not(target_os = "macos"))]
    let mdm_plist: Option<&Path> = None;

    let managed_dirs = managed_enterprise_dirs();
    resolve_managed_org_policy_from_sources(config_dir, mdm_plist, &managed_dirs, true, now_secs)
}

/// Path-injectable variant of [`resolve_managed_org_policy`] for unit and security tests.
pub fn resolve_managed_org_policy_from_sources(
    config_dir: Option<&Path>,
    mdm_plist_path: Option<&Path>,
    managed_dirs: &[PathBuf],
    require_admin_ownership: bool,
    now_secs: i64,
) -> ManagedOrgPolicyResolution {
    let pinned = match load_pinned_org_key_from_sources(
        config_dir,
        mdm_plist_path,
        managed_dirs,
        require_admin_ownership,
    ) {
        Ok(Some(k)) if k.is_mdm_pinned() => k,
        Ok(_) => return ManagedOrgPolicyResolution::NotManaged,
        Err(err) => {
            let mdm_exists = mdm_plist_path.is_some_and(|p| std::fs::symlink_metadata(p).is_ok())
                || managed_dirs
                    .iter()
                    .any(|d| std::fs::symlink_metadata(d.join(ORG_TRUST_ROOT_FILE)).is_ok());
            if mdm_exists {
                return ManagedOrgPolicyResolution::MdmPinnedInvalid(err);
            }
            return ManagedOrgPolicyResolution::NotManaged;
        }
    };

    let mut search_dirs = Vec::new();
    if let Some(dir) = &pinned.managed_dir {
        search_dirs.push(dir.clone());
    }
    for dir in managed_dirs {
        if !search_dirs.contains(dir) {
            search_dirs.push(dir.clone());
        }
    }

    for dir in &search_dirs {
        let bundle_path = dir.join(MANAGED_ORG_POLICY_BUNDLE_FILE);
        if std::fs::symlink_metadata(&bundle_path).is_err() {
            continue;
        }
        if require_admin_ownership {
            if let Err(err) =
                verify_managed_paths_ownership(dir, &[&bundle_path], is_admin_owned_non_writable)
            {
                return ManagedOrgPolicyResolution::MdmPinnedInvalid(err);
            }
        }
        let raw = match read_regular_file_bounded(&bundle_path, MAX_REMOTE_CONFIG_BYTES) {
            Ok(Some(raw)) => raw,
            Ok(None) => continue,
            Err(err) => return ManagedOrgPolicyResolution::MdmPinnedInvalid(err),
        };
        let bundle: OrgPolicyBundle = match serde_json::from_str(&raw) {
            Ok(b) => b,
            Err(err) => {
                return ManagedOrgPolicyResolution::MdmPinnedInvalid(format!(
                    "failed to parse managed enterprise policy bundle {}: {err}",
                    bundle_path.display()
                ));
            }
        };
        if let Err(err) = bundle.verify(&pinned.key, now_secs) {
            return ManagedOrgPolicyResolution::MdmPinnedInvalid(err);
        }
        let mut transport_policy = bundle.transport_policy();
        if bundle.version == ORG_POLICY_BUNDLE_VERSION_V1 && bundle.relay_url.is_some() {
            transport_policy.lock_relay_url = true;
        }
        return ManagedOrgPolicyResolution::Verified(VerifiedOrgPolicy {
            org_id: bundle.org_id.clone(),
            bundle_version: bundle.version,
            relay_url: bundle
                .relay_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            remote_approval: bundle.remote_approval,
            allow_pty_input: bundle.allow_pty_input,
            transport_policy,
            mdm_enforced: true,
        });
    }

    ManagedOrgPolicyResolution::MdmPinnedInvalid(format!(
        "MDM org trust root is pinned, but no valid signed {} was found in managed directories",
        MANAGED_ORG_POLICY_BUNDLE_FILE
    ))
}

pub const REMOTE_CONFIG_SCHEMA_VERSION: u32 = 1;
const MAX_REMOTE_CONFIG_BYTES: u64 = 1024 * 1024;

fn default_remote_config_version() -> u32 {
    REMOTE_CONFIG_SCHEMA_VERSION
}

/// Persisted remote-control configuration loaded by `wayloded --relay`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteControlConfig {
    #[serde(default = "default_remote_config_version")]
    pub version: u32,
    #[serde(default)]
    pub tier: Tier,
    #[serde(default)]
    pub remote_control_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    /// Separate entitlement for `pty.input` RCE surface (Opus P0-7); off by default.
    #[serde(default)]
    pub pty_input_entitled: bool,
    #[serde(default = "default_keychain_access_group")]
    pub keychain_access_group: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_policy_bundle: Option<OrgPolicyBundle>,
    /// Optional workspace roots whose `.devmap/workspace.json` files are read
    /// dynamically by `wayloded --relay`.
    #[serde(default)]
    pub workspace_roots: Vec<PathBuf>,
    /// Loopback `ws://` override strictly for local/unit tests; never enabled
    /// for non-loopback URLs.
    #[serde(default)]
    pub allow_insecure_loopback: bool,
}

fn default_keychain_access_group() -> String {
    DEFAULT_KEYCHAIN_ACCESS_GROUP.to_string()
}

impl Default for RemoteControlConfig {
    fn default() -> Self {
        Self {
            version: REMOTE_CONFIG_SCHEMA_VERSION,
            tier: Tier::Free,
            remote_control_enabled: false,
            relay_url: None,
            pty_input_entitled: false,
            keychain_access_group: default_keychain_access_group(),
            org_policy_bundle: None,
            workspace_roots: Vec::new(),
            allow_insecure_loopback: false,
        }
    }
}

impl RemoteControlConfig {
    /// Loads `remote-control.json` from `config_dir`. When absent, returns the
    /// safe Free/disabled default so `wayloded --relay` refuses with exit 4.
    pub fn load_from_dir(config_dir: &Path) -> Result<Self, String> {
        use std::io::Read as _;
        let path = config_dir.join(REMOTE_CONFIG_FILE);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(format!(
                        "refusing symlinked or non-regular remote config {}",
                        path.display()
                    ));
                }
                if meta.len() > MAX_REMOTE_CONFIG_BYTES {
                    return Err(format!(
                        "remote config {} exceeds {} byte cap",
                        path.display(),
                        MAX_REMOTE_CONFIG_BYTES
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("failed to stat {}: {e}", path.display())),
        }
        let file = std::fs::File::open(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let mut buf = Vec::new();
        file.take(MAX_REMOTE_CONFIG_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        if buf.len() as u64 > MAX_REMOTE_CONFIG_BYTES {
            return Err(format!(
                "remote config {} exceeds {} byte cap",
                path.display(),
                MAX_REMOTE_CONFIG_BYTES
            ));
        }
        let value: serde_json::Value = serde_json::from_slice(&buf)
            .map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
        if let Some(raw_version) = value.get("version") {
            let Some(version) = raw_version.as_u64() else {
                return Err(format!(
                    "{} has an invalid schema version field",
                    path.display()
                ));
            };
            if version > u64::from(REMOTE_CONFIG_SCHEMA_VERSION) {
                return Err(format!(
                    "{} uses schema version {version}, which is newer than this build supports ({REMOTE_CONFIG_SCHEMA_VERSION}). Update Waylode.",
                    path.display()
                ));
            }
            if version == 0 {
                return Err(format!(
                    "{} has unsupported schema version 0",
                    path.display()
                ));
            }
        }
        let mut parsed: Self = serde_json::from_value(value)
            .map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
        parsed.version = REMOTE_CONFIG_SCHEMA_VERSION;
        Ok(parsed)
    }
}

/// Validated, ready-to-run relay settings produced only after all tier, opt-in,
/// URL, and Enterprise bundle checks succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveRelayConfig {
    pub tier: Tier,
    pub relay_url: String,
    pub remote_approval_policy: RemoteApprovalPolicy,
    pub pty_input_entitled: bool,
    pub keychain_access_group: String,
    pub org_id: Option<String>,
    pub workspace_roots: Vec<PathBuf>,
    pub transport_policy: RelayTransportPolicy,
}

/// Why `wayloded --relay` refused to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayGateError {
    /// Hard Free/Local invariant: exit code `4`, zero sockets/network opened.
    FreeOrDisabled(String),
    /// Enterprise policy bundle missing signature / expired / invalid.
    InvalidEnterpriseBundle(String),
    /// Invalid or insecure relay URL.
    InvalidRelayUrl(String),
}

impl RelayGateError {
    pub fn exit_code(&self) -> i32 {
        match self {
            RelayGateError::FreeOrDisabled(_) => EXIT_CODE_FREE_OR_DISABLED,
            RelayGateError::InvalidEnterpriseBundle(_) | RelayGateError::InvalidRelayUrl(_) => 1,
        }
    }
}

impl std::fmt::Display for RelayGateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RelayGateError::FreeOrDisabled(msg)
            | RelayGateError::InvalidEnterpriseBundle(msg)
            | RelayGateError::InvalidRelayUrl(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for RelayGateError {}

/// Validates whether `wayloded --relay` is permitted to start.
///
/// Must be called **before** acquiring locks, binding sockets, or opening any
/// network connection. Returns `Err(RelayGateError::FreeOrDisabled(_))`
/// (exit code `4`) whenever `tier == Free` or `!remote_control_enabled`.
pub fn evaluate_relay_gate(
    cfg: &RemoteControlConfig,
    pinned_org_key: Option<&VerifyingKey>,
    now_secs: i64,
) -> Result<EffectiveRelayConfig, RelayGateError> {
    evaluate_relay_gate_with_managed_policy(
        cfg,
        &ManagedOrgPolicyResolution::NotManaged,
        pinned_org_key,
        now_secs,
    )
}

/// Evaluates whether `wayloded --relay` is permitted to start, enforcing
/// MDM-pinned enterprise policy bundles fail-closed ahead of user config.
pub fn evaluate_relay_gate_with_managed_policy(
    cfg: &RemoteControlConfig,
    managed_policy: &ManagedOrgPolicyResolution,
    pinned_org_key: Option<&VerifyingKey>,
    now_secs: i64,
) -> Result<EffectiveRelayConfig, RelayGateError> {
    if let ManagedOrgPolicyResolution::MdmPinnedInvalid(reason) = managed_policy {
        return Err(RelayGateError::InvalidEnterpriseBundle(reason.clone()));
    }

    let managed_verified = match managed_policy {
        ManagedOrgPolicyResolution::Verified(v) => Some(v),
        ManagedOrgPolicyResolution::NotManaged => None,
        ManagedOrgPolicyResolution::MdmPinnedInvalid(_) => unreachable!(),
    };

    let effective_tier = if managed_verified.is_some() {
        Tier::Enterprise
    } else {
        cfg.tier
    };

    if !effective_tier.allows_remote_control() {
        return Err(RelayGateError::FreeOrDisabled(
            "remote control relay is disabled on the free tier; refusing to open any socket or network connection"
                .into(),
        ));
    }
    if !cfg.remote_control_enabled {
        return Err(RelayGateError::FreeOrDisabled(
            "remote_control opt-in is disabled; refusing to open any socket or network connection"
                .into(),
        ));
    }

    let mut remote_approval_policy = RemoteApprovalPolicy::Allow;
    let mut pty_input_entitled = cfg.pty_input_entitled;
    let mut org_id = None;
    let mut transport_policy = RelayTransportPolicy::default();
    let mut relay_url = cfg
        .relay_url
        .clone()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_CLOUD_RELAY_URL.to_string());

    if let Some(verified) = managed_verified {
        remote_approval_policy = verified.remote_approval;
        pty_input_entitled = cfg.pty_input_entitled && verified.allow_pty_input;
        org_id = Some(verified.org_id.clone());
        transport_policy = verified.transport_policy.clone();
        if let Some(bundle_url) = &verified.relay_url {
            if !bundle_url.trim().is_empty() {
                let user_relay_missing = cfg
                    .relay_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_none();
                if transport_policy.lock_relay_url || user_relay_missing {
                    relay_url = bundle_url.clone();
                }
            }
        }
    } else if effective_tier == Tier::Enterprise {
        if let Some(bundle) = &cfg.org_policy_bundle {
            let org_key = pinned_org_key.ok_or_else(|| {
                RelayGateError::InvalidEnterpriseBundle(
                    "enterprise policy bundle present but no pinned org verifying key was supplied"
                        .into(),
                )
            })?;
            bundle
                .verify(org_key, now_secs)
                .map_err(RelayGateError::InvalidEnterpriseBundle)?;
            remote_approval_policy = bundle.remote_approval;
            // Org bundle can only narrow, never unilaterally enable pty_input
            // without explicit local entitlement too.
            pty_input_entitled = cfg.pty_input_entitled && bundle.allow_pty_input;
            org_id = Some(bundle.org_id.clone());
            transport_policy = bundle.transport_policy();
            if let Some(bundle_url) = &bundle.relay_url {
                if !bundle_url.trim().is_empty() {
                    relay_url = bundle_url.clone();
                }
            }
        } else if cfg
            .relay_url
            .as_deref()
            .is_some_and(|u| !is_default_cloud_relay_url(u))
        {
            return Err(RelayGateError::InvalidEnterpriseBundle(
                "enterprise BYOC relay_url requires a valid offline org-signed policy bundle"
                    .into(),
            ));
        }
    } else if cfg
        .relay_url
        .as_deref()
        .is_some_and(|u| !u.trim().is_empty() && !is_default_cloud_relay_url(u))
        && !cfg.allow_insecure_loopback
    {
        return Err(RelayGateError::InvalidRelayUrl(format!(
            "custom BYOC relay_url is only permitted on enterprise tier (got tier '{}')",
            effective_tier.as_str()
        )));
    }

    validate_relay_url(&relay_url, cfg.allow_insecure_loopback)?;

    Ok(EffectiveRelayConfig {
        tier: effective_tier,
        relay_url,
        remote_approval_policy,
        pty_input_entitled,
        keychain_access_group: cfg.keychain_access_group.clone(),
        org_id,
        workspace_roots: cfg.workspace_roots.clone(),
        transport_policy,
    })
}

fn validate_relay_url(raw: &str, allow_insecure_loopback: bool) -> Result<(), RelayGateError> {
    let parsed = url::Url::parse(raw)
        .map_err(|e| RelayGateError::InvalidRelayUrl(format!("invalid relay_url {raw:?}: {e}")))?;
    match parsed.scheme() {
        "wss" => {
            if parsed.host_str().is_none() {
                return Err(RelayGateError::InvalidRelayUrl(
                    "relay_url must include a host".into(),
                ));
            }
            Ok(())
        }
        "ws" if allow_insecure_loopback => {
            let is_loopback = matches!(
                parsed.host_str(),
                Some("127.0.0.1") | Some("localhost") | Some("[::1]") | Some("::1")
            );
            if !is_loopback {
                return Err(RelayGateError::InvalidRelayUrl(
                    "plaintext ws:// is refused for non-loopback hosts".into(),
                ));
            }
            Ok(())
        }
        other => Err(RelayGateError::InvalidRelayUrl(format!(
            "relay_url scheme must be wss:// (got {other}://)"
        ))),
    }
}

/// Acquires the dedicated `wayloded-relay.lock` single-owner lock.
pub fn acquire_relay_lock(dir: &Path, version: &str) -> Acquire {
    daemon_lock::acquire_named(dir, RELAY_LOCK_FILE, version)
}

/// Probes whether another `wayloded --relay` holds `wayloded-relay.lock`.
pub fn relay_running(dir: &Path) -> Result<Option<Owner>, String> {
    daemon_lock::running_named(dir, RELAY_LOCK_FILE)
}

/// One dynamically discovered, trust-verified repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedWorkspaceRepo {
    pub name: String,
    pub root: PathBuf,
    pub db_path: PathBuf,
}

/// Result of dynamically reading `workspace_registry` + `repository_trust`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceDiscovery {
    pub trusted: Vec<TrustedWorkspaceRepo>,
    pub skipped_untrusted: Vec<String>,
    pub errors: Vec<String>,
}

/// Reads registered workspaces dynamically via `workspace_registry::list` and
/// filters them through `repository_trust::require` so `wayloded --relay`
/// never touches untrusted repositories and needs no `<REPO>...` CLI arguments.
pub fn discover_trusted_repositories(workspace_roots: &[PathBuf]) -> WorkspaceDiscovery {
    let mut discovery = WorkspaceDiscovery::default();
    let mut seen = std::collections::HashSet::new();

    for root in workspace_roots {
        let root_str = root.to_string_lossy();
        match workspace_registry::list(&root_str) {
            Ok(snapshot) => {
                for entry in snapshot.repos {
                    if !seen.insert(entry.root.clone()) {
                        continue;
                    }
                    let repo_path = Path::new(&entry.root);
                    match repository_trust::require(repo_path) {
                        Ok(()) => discovery.trusted.push(TrustedWorkspaceRepo {
                            name: entry.name,
                            root: PathBuf::from(entry.root),
                            db_path: PathBuf::from(entry.db_path),
                        }),
                        Err(_) => discovery.skipped_untrusted.push(entry.root),
                    }
                }
            }
            Err(err) => {
                discovery
                    .errors
                    .push(format!("{}: {}", root.display(), err.message()));
            }
        }
    }

    discovery
}

/// Status of the host Keychain / Data Protection Access Group.
///
/// Reported explicitly so `wayloded --relay` never hangs waiting on a locked
/// macOS login Keychain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum KeychainStatus {
    Unlocked { access_group: String },
    KeychainLocked { reason: String },
    Unavailable { reason: String },
}

impl KeychainStatus {
    pub fn is_unlocked(&self) -> bool {
        matches!(self, KeychainStatus::Unlocked { .. })
    }

    pub fn is_locked(&self) -> bool {
        matches!(self, KeychainStatus::KeychainLocked { .. })
    }
}

/// Pluggable non-blocking Keychain status probe for tests and platform drivers.
pub trait KeychainProbe: Send + Sync {
    fn probe(&self, access_group: &str) -> KeychainStatus;
}

/// Platform Keychain probe. On macOS checks `SecKeychainGetStatus` in `<1ms`
/// without triggering any GUI unlock prompt.
#[derive(Debug, Default, Clone)]
pub struct PlatformKeychainProbe;

impl KeychainProbe for PlatformKeychainProbe {
    fn probe(&self, access_group: &str) -> KeychainStatus {
        probe_keychain_status(access_group)
    }
}

#[cfg(target_os = "macos")]
mod macos_keychain_probe {
    use std::ffi::c_void;

    type SecKeychainRef = *mut c_void;
    type CFTypeRef = *const c_void;
    type OSStatus = i32;

    const K_SEC_UNLOCK_STATE_STATUS: u32 = 1;
    const K_SEC_READ_PERM_STATUS: u32 = 2;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecKeychainCopyDefault(keychain: *mut SecKeychainRef) -> OSStatus;
        fn SecKeychainGetStatus(keychain: SecKeychainRef, keychain_status: *mut u32) -> OSStatus;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: CFTypeRef);
    }

    pub(super) fn probe(access_group: &str) -> super::KeychainStatus {
        let mut kc: SecKeychainRef = std::ptr::null_mut();
        // SAFETY: `kc` is a valid out-pointer; retained by Security.framework on rc == 0.
        let copy_rc = unsafe { SecKeychainCopyDefault(&mut kc) };
        if copy_rc != 0 || kc.is_null() {
            return super::KeychainStatus::Unavailable {
                reason: format!("no default macOS Keychain available (OSStatus {copy_rc})"),
            };
        }
        let mut status: u32 = 0;
        // SAFETY: `kc` is a valid retained SecKeychainRef and `status` is an initialized out-pointer.
        let status_rc = unsafe { SecKeychainGetStatus(kc, &mut status) };
        // SAFETY: `kc` was retained by SecKeychainCopyDefault and is non-null.
        unsafe { CFRelease(kc as CFTypeRef) };

        if status_rc != 0 {
            return super::KeychainStatus::Unavailable {
                reason: format!("macOS Keychain status unreadable (OSStatus {status_rc})"),
            };
        }
        if (status & K_SEC_UNLOCK_STATE_STATUS) == 0 {
            return super::KeychainStatus::KeychainLocked {
                reason: "macOS Keychain is locked; waiting for unlock or Data Protection handoff"
                    .to_string(),
            };
        }
        if (status & K_SEC_READ_PERM_STATUS) == 0 {
            return super::KeychainStatus::KeychainLocked {
                reason: "macOS Keychain is not readable without user unlock".to_string(),
            };
        }
        super::KeychainStatus::Unlocked {
            access_group: access_group.to_string(),
        }
    }
}

/// Non-blocking (<1ms) Keychain probe. Never triggers a GUI prompt or hangs.
pub fn probe_keychain_status(access_group: &str) -> KeychainStatus {
    if access_group.trim().is_empty() {
        return KeychainStatus::Unavailable {
            reason: "keychain_access_group is empty".into(),
        };
    }
    #[cfg(target_os = "macos")]
    {
        macos_keychain_probe::probe(access_group)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = access_group;
        KeychainStatus::Unavailable {
            reason: "OS Secret Service trust anchor is not provisioned on this platform".into(),
        }
    }
}
