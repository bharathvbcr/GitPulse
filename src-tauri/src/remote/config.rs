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
pub const DEFAULT_CLOUD_RELAY_URL: &str = "wss://relay.gitpulse.dev";

/// Default macOS Data Protection Keychain Access Group shared between
/// Waylode Desktop and `wayloded --relay` in notarized builds.
pub const DEFAULT_KEYCHAIN_ACCESS_GROUP: &str = "com.gitpulse.desktop.shared";

/// Persisted config file name inside the Waylode config directory.
pub const REMOTE_CONFIG_FILE: &str = "remote-control.json";

/// Persisted state file observed by hooks/Desktop so active holds release to
/// native prompts immediately on downgrade, WS close `4003`, revocation
/// staleness, or keychain lock.
pub const REMOTE_APPROVAL_STATE_FILE: &str = "remote-approval.state";

const ORG_BUNDLE_DOMAIN: &[u8] = b"gitpulse-enterprise-policy/v1\0";
const POLICY_BUNDLE_V2_DOMAIN: &str = "gitpulse-policy-bundle/v1\0";
const POLICY_BUNDLES_FILE: &str = "policy-bundles.json";
const POLICY_BUNDLE_STATE_FILE: &str = "policy-bundle-state.json";
const MAX_POLICY_BUNDLE_BYTES: u64 = 128 * 1024;
const CLOCK_SKEW_SECS: i64 = 300;
const MAX_ORG_BUNDLE_TTL_SECS: i64 = 365 * 24 * 3600;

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

/// Offline org-signed Enterprise license and policy bundle (Opus R9).
///
/// Verified against a pinned org Ed25519 verifying key from a non-agent-writable
/// trust root (MDM / Keychain / embedded enterprise key), never from an
/// agent-writable user file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrgPolicyBundle {
    pub org_id: String,
    pub tier: Tier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    pub remote_approval: RemoteApprovalPolicy,
    #[serde(default)]
    pub allow_pty_input: bool,
    /// Unix seconds.
    pub issued_at: i64,
    /// Unix seconds.
    pub expires_at: i64,
    pub key_id: String,
    /// Base64-encoded 64-byte Ed25519 signature over canonical bundle payload.
    pub sig_ed25519_b64: String,
}

impl OrgPolicyBundle {
    /// Canonical domain-separated bytes signed by the organization's Ed25519 key.
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut hasher = Sha256::new();
        hasher.update(ORG_BUNDLE_DOMAIN);
        let relay = self.relay_url.as_deref().unwrap_or("");
        let policy = match self.remote_approval {
            RemoteApprovalPolicy::Allow => "allow",
            RemoteApprovalPolicy::StepUp => "step_up",
            RemoteApprovalPolicy::Deny => "deny",
        };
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
        let mut out = Vec::with_capacity(ORG_BUNDLE_DOMAIN.len() + 32);
        out.extend_from_slice(ORG_BUNDLE_DOMAIN);
        out.extend_from_slice(&hasher.finalize());
        out
    }

    /// Creates and signs an offline Enterprise policy bundle (primarily for
    /// tests and enterprise provisioning tooling).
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
            org_id: org_id.into(),
            tier: Tier::Enterprise,
            relay_url,
            remote_approval,
            allow_pty_input,
            issued_at,
            expires_at,
            key_id: key_id.into(),
            sig_ed25519_b64: String::new(),
        };
        let sig = signing_key.sign(&bundle.signing_bytes());
        bundle.sig_ed25519_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
        bundle
    }

    /// Verifies signature, tier, time window, and field sanity against a pinned
    /// organization Ed25519 verifying key.
    pub fn verify(&self, pinned_org_key: &VerifyingKey, now_secs: i64) -> Result<(), String> {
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
            return Err("enterprise policy bundle is expired".into());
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

/// Optional remote-control policy section unifying Waylode Primary's
/// `OrgPolicyBundle` controls with Labs' `PolicyBundleSpec` (v2 schema).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PolicyBundleRemoteControls {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default)]
    pub remote_approval: RemoteApprovalPolicy,
    #[serde(default)]
    pub allow_pty_input: bool,
}

/// Unified v2 policy bundle specification shared across Waylode Labs,
/// Waylode Primary, and Manvi.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyBundleSpec {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub allowed_commands: Vec<String>,
    #[serde(default)]
    pub forbidden_changes: Vec<String>,
    #[serde(default)]
    pub sample_commands: Vec<String>,
    #[serde(default)]
    pub sample_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_controls: Option<PolicyBundleRemoteControls>,
}

/// Signed unified v2 org policy bundle envelope using canonical
/// `gitpulse-policy-bundle/v1\0` Ed25519 signing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedPolicyBundleV2 {
    pub space_id: String,
    pub version: i64,
    pub bundle_json: String,
    pub signature_b64: String,
    pub signer_device_id: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

impl SignedPolicyBundleV2 {
    /// Canonical domain-separated signing message matching Labs and Manvi:
    /// `"gitpulse-policy-bundle/v1\0" || space_id || "\0" || version || "\0" || sha256`.
    pub fn signing_message(space_id: &str, version: i64, sha256_hex: &str) -> Vec<u8> {
        format!("{POLICY_BUNDLE_V2_DOMAIN}{space_id}\0{version}\0{sha256_hex}").into_bytes()
    }

    /// Creates and signs a unified v2 policy bundle (used in tests and provisioning).
    pub fn sign(
        signing_key: &SigningKey,
        space_id: impl Into<String>,
        version: i64,
        signer_device_id: impl Into<String>,
        spec: &PolicyBundleSpec,
    ) -> Result<Self, String> {
        let space_id = space_id.into();
        let signer_device_id = signer_device_id.into();
        let bundle_json = serde_json::to_string(spec)
            .map_err(|e| format!("failed to serialize unified v2 policy bundle: {e}"))?;
        let sha256 = hex_encode_lower(&Sha256::digest(bundle_json.as_bytes()));
        let msg = Self::signing_message(&space_id, version, &sha256);
        let sig = signing_key.sign(&msg);
        let signature_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
        Ok(Self {
            space_id,
            version,
            bundle_json,
            signature_b64,
            signer_device_id,
            sha256,
            created_at: None,
        })
    }

    /// Verifies digest, strict Ed25519 signature, and parses the inner `PolicyBundleSpec`.
    pub fn verify(&self, pinned_org_key: &VerifyingKey) -> Result<PolicyBundleSpec, String> {
        if self.space_id.trim().is_empty() || self.space_id.len() > 128 {
            return Err("unified policy bundle has invalid space_id".into());
        }
        if self.signer_device_id.trim().is_empty() || self.signer_device_id.len() > 128 {
            return Err("unified policy bundle has invalid signer_device_id".into());
        }
        if self.version <= 0 {
            return Err("unified policy bundle version must be positive".into());
        }
        if self.bundle_json.is_empty() || self.bundle_json.len() as u64 > MAX_POLICY_BUNDLE_BYTES {
            return Err("unified policy bundle payload is empty or exceeds size limit".into());
        }
        let computed_sha = hex_encode_lower(&Sha256::digest(self.bundle_json.as_bytes()));
        if !computed_sha.eq_ignore_ascii_case(self.sha256.trim()) {
            return Err("unified policy bundle sha256 digest mismatch".into());
        }
        let sig_bytes = base64::engine::general_purpose::STANDARD
            .decode(self.signature_b64.trim())
            .map_err(|e| format!("unified policy bundle signature is not valid base64: {e}"))?;
        let sig_arr: [u8; 64] = sig_bytes
            .try_into()
            .map_err(|_| "unified policy bundle signature must be exactly 64 bytes".to_string())?;
        let signature = Signature::from_bytes(&sig_arr);
        let msg = Self::signing_message(&self.space_id, self.version, &computed_sha);
        pinned_org_key
            .verify_strict(&msg, &signature)
            .map_err(|_| {
                "unified policy bundle Ed25519 signature verification failed".to_string()
            })?;
        let spec: PolicyBundleSpec = serde_json::from_str(&self.bundle_json)
            .map_err(|e| format!("unified policy bundle JSON is malformed: {e}"))?;
        if spec.id.trim().is_empty()
            || spec.name.trim().is_empty()
            || spec.version.trim().is_empty()
        {
            return Err(
                "unified policy bundle spec requires non-empty id, name, and version".into(),
            );
        }
        Ok(spec)
    }
}

/// Compatibility adapter supporting both unified v2 policy bundles and legacy
/// `gitpulse-enterprise-policy/v1\0` offline files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedOrgPolicyBundle {
    V2(SignedPolicyBundleV2),
    Legacy(OrgPolicyBundle),
}

/// Parses either a unified v2 [`SignedPolicyBundleV2`] or a legacy offline
/// [`OrgPolicyBundle`] (`gitpulse-enterprise-policy/v1\0`) from JSON bytes.
pub fn parse_org_policy_bundle_json(raw: &[u8]) -> Result<ParsedOrgPolicyBundle, String> {
    if raw.len() as u64 > MAX_POLICY_BUNDLE_BYTES {
        return Err("org policy bundle exceeds size cap".into());
    }
    let val: serde_json::Value = serde_json::from_slice(raw)
        .map_err(|e| format!("malformed org policy bundle JSON: {e}"))?;
    if val.get("bundle_json").is_some() && val.get("signature_b64").is_some() {
        let v2: SignedPolicyBundleV2 = serde_json::from_value(val)
            .map_err(|e| format!("invalid unified v2 policy bundle: {e}"))?;
        return Ok(ParsedOrgPolicyBundle::V2(v2));
    }
    if val.get("sig_ed25519_b64").is_some() && val.get("org_id").is_some() {
        let legacy: OrgPolicyBundle = serde_json::from_value(val)
            .map_err(|e| format!("invalid legacy offline org policy bundle: {e}"))?;
        return Ok(ParsedOrgPolicyBundle::Legacy(legacy));
    }
    Err(
        "unrecognized org policy bundle format (expected unified v2 or legacy offline bundle)"
            .into(),
    )
}

/// Read-only summary of the active org policy bundle surfaced in Primary UI
/// (`PolicyActivity.svelte`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveOrgPolicySummary {
    pub bundle_id: String,
    pub name: String,
    pub version: String,
    pub signer_fingerprint: String,
    pub source: String,
    pub allowed_commands: Vec<String>,
    pub forbidden_changes: Vec<String>,
    pub allowed_commands_count: usize,
    pub forbidden_changes_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_controls: Option<PolicyBundleRemoteControls>,
}

#[derive(Debug, Deserialize)]
struct StoredPolicyBundleFile {
    #[serde(default)]
    active: Option<PolicyBundleSpec>,
}

/// Reads the active org policy bundle summary from `config_dir` (checking
/// `policy-bundles.json` first, then `remote-control.json` v2/legacy bundles).
pub fn load_active_org_policy_summary(config_dir: &Path) -> Option<ActiveOrgPolicySummary> {
    let bundles_path = config_dir.join(POLICY_BUNDLES_FILE);
    if let Ok(bytes) = std::fs::read(&bundles_path) {
        if (bytes.len() as u64) <= MAX_POLICY_BUNDLE_BYTES {
            if let Ok(parsed) = serde_json::from_slice::<StoredPolicyBundleFile>(&bytes) {
                if let Some(spec) = parsed.active {
                    let digest = serde_json::to_vec(&spec)
                        .ok()
                        .map(|enc| hex_encode_lower(&Sha256::digest(&enc)))
                        .unwrap_or_default();
                    let state_fp = std::fs::read(config_dir.join(POLICY_BUNDLE_STATE_FILE))
                        .ok()
                        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                        .and_then(|v| {
                            v.get("spaces")
                                .and_then(|s| s.as_object())
                                .and_then(|map| map.values().next())
                                .and_then(|rec| rec.get("sha256"))
                                .and_then(|s| s.as_str())
                                .map(ToString::to_string)
                        });
                    return Some(ActiveOrgPolicySummary {
                        bundle_id: spec.id,
                        name: spec.name,
                        version: spec.version,
                        signer_fingerprint: state_fp.unwrap_or(digest),
                        source: "unified_v2".into(),
                        allowed_commands_count: spec.allowed_commands.len(),
                        forbidden_changes_count: spec.forbidden_changes.len(),
                        allowed_commands: spec.allowed_commands,
                        forbidden_changes: spec.forbidden_changes,
                        remote_controls: spec.remote_controls,
                    });
                }
            }
        }
    }

    let cfg = RemoteControlConfig::load_from_dir(config_dir).ok()?;
    if let Some(v2) = cfg.org_policy_bundle_v2 {
        if let Ok(spec) = serde_json::from_str::<PolicyBundleSpec>(&v2.bundle_json) {
            return Some(ActiveOrgPolicySummary {
                bundle_id: spec.id,
                name: spec.name,
                version: format!("v{} ({})", v2.version, spec.version),
                signer_fingerprint: if !v2.sha256.is_empty() {
                    v2.sha256
                } else {
                    v2.signer_device_id
                },
                source: "unified_v2".into(),
                allowed_commands_count: spec.allowed_commands.len(),
                forbidden_changes_count: spec.forbidden_changes.len(),
                allowed_commands: spec.allowed_commands,
                forbidden_changes: spec.forbidden_changes,
                remote_controls: spec.remote_controls,
            });
        }
    }
    if let Some(legacy) = cfg.org_policy_bundle {
        return Some(ActiveOrgPolicySummary {
            bundle_id: legacy.org_id.clone(),
            name: format!("{} (legacy offline)", legacy.org_id),
            version: "v1-offline".into(),
            signer_fingerprint: legacy.key_id,
            source: "legacy_offline".into(),
            allowed_commands: Vec::new(),
            forbidden_changes: Vec::new(),
            allowed_commands_count: 0,
            forbidden_changes_count: 0,
            remote_controls: Some(PolicyBundleRemoteControls {
                relay_url: legacy.relay_url,
                remote_approval: legacy.remote_approval,
                allow_pty_input: legacy.allow_pty_input,
            }),
        });
    }
    None
}

fn hex_encode_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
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
    /// Unified v2 org-signed policy bundle (optional; preferred over legacy
    /// `org_policy_bundle` when present).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_policy_bundle_v2: Option<SignedPolicyBundleV2>,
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
            org_policy_bundle_v2: None,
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
    if !cfg.tier.allows_remote_control() {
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
    let mut relay_url = cfg
        .relay_url
        .clone()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_CLOUD_RELAY_URL.to_string());

    if cfg.tier == Tier::Enterprise {
        if let Some(bundle_v2) = &cfg.org_policy_bundle_v2 {
            let org_key = pinned_org_key.ok_or_else(|| {
                RelayGateError::InvalidEnterpriseBundle(
                    "unified v2 policy bundle present but no pinned org verifying key was supplied"
                        .into(),
                )
            })?;
            let spec = bundle_v2
                .verify(org_key)
                .map_err(RelayGateError::InvalidEnterpriseBundle)?;
            org_id = Some(bundle_v2.space_id.clone());
            if let Some(rc) = spec.remote_controls {
                remote_approval_policy = rc.remote_approval;
                pty_input_entitled = cfg.pty_input_entitled && rc.allow_pty_input;
                if let Some(bundle_url) = rc.relay_url {
                    if !bundle_url.trim().is_empty() {
                        relay_url = bundle_url;
                    }
                }
            }
        } else if let Some(bundle) = &cfg.org_policy_bundle {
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
            if let Some(bundle_url) = &bundle.relay_url {
                if !bundle_url.trim().is_empty() {
                    relay_url = bundle_url.clone();
                }
            }
        } else if cfg
            .relay_url
            .as_deref()
            .is_some_and(|u| u.trim() != DEFAULT_CLOUD_RELAY_URL)
        {
            return Err(RelayGateError::InvalidEnterpriseBundle(
                "enterprise BYOC relay_url requires a valid offline org-signed policy bundle"
                    .into(),
            ));
        }
    } else if cfg
        .relay_url
        .as_deref()
        .is_some_and(|u| !u.trim().is_empty() && u.trim() != DEFAULT_CLOUD_RELAY_URL)
        && !cfg.allow_insecure_loopback
    {
        return Err(RelayGateError::InvalidRelayUrl(format!(
            "custom BYOC relay_url is only permitted on enterprise tier (got tier '{}')",
            cfg.tier.as_str()
        )));
    }

    validate_relay_url(&relay_url, cfg.allow_insecure_loopback)?;

    Ok(EffectiveRelayConfig {
        tier: cfg.tier,
        relay_url,
        remote_approval_policy,
        pty_input_entitled,
        keychain_access_group: cfg.keychain_access_group.clone(),
        org_id,
        workspace_roots: cfg.workspace_roots.clone(),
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
