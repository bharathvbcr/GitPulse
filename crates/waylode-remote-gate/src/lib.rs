//! Shared remote-control tier gating, Enterprise BYOC org policy bundle
//! verification, relay URL validation, and edition-boundary contract for
//! Waylode Primary and Waylode Labs.
//!
//! # Hard Free/Local Invariant
//!
//! On the `free` tier, or whenever `remote_control_enabled` is `false`,
//! `wayloded --relay` MUST refuse and exit with [`EXIT_CODE_FREE_OR_DISABLED`]
//! (`4`) **before** opening any Unix socket or network connection.
//!
//! # Strict Security Defaults
//!
//! - Default cloud relay URL is [`DEFAULT_CLOUD_RELAY_URL`] (`wss://relay.waylode.dev`),
//!   with read-only legacy fallback [`LEGACY_CLOUD_RELAY_URL`] (`wss://relay.gitpulse.dev`).
//! - Default macOS Keychain Access Group is [`DEFAULT_KEYCHAIN_ACCESS_GROUP`]
//!   (`dev.vbcr.waylode.shared`), with read-only legacy fallback
//!   [`LEGACY_KEYCHAIN_ACCESS_GROUP`] (`com.gitpulse.desktop.shared`).
//! - Default trust anchor service is [`TRUST_ANCHOR_SERVICE`]
//!   (`dev.vbcr.waylode.remote-trust`), with read-only legacy fallback
//!   [`LEGACY_TRUST_ANCHOR_SERVICE`] (`com.gitpulse.desktop.remote-trust`).
//! - Custom BYOC `relay_url` overrides require [`Tier::Enterprise`] and a valid,
//!   verified [`OrgPolicyBundle`]. Agent-writable `tools.json` files are never
//!   consulted for relay URL overrides.
//! - [`PaywallMode::TestingWhileBillingPending`] NEVER waives
//!   [`is_primary_offline`], [`evaluate_relay_gate`] Free/disabled refusal, or
//!   Enterprise policy / BYOC bundle gates.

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

/// Legacy GitPulse cloud relay WebSocket URL accepted as read-only fallback.
pub const LEGACY_CLOUD_RELAY_URL: &str = "wss://relay.gitpulse.dev";

/// Default macOS Data Protection Keychain Access Group shared between
/// Waylode Desktop and `wayloded --relay` in notarized builds.
pub const DEFAULT_KEYCHAIN_ACCESS_GROUP: &str = "dev.vbcr.waylode.shared";

/// Legacy GitPulse macOS Keychain Access Group checked as read-only fallback.
pub const LEGACY_KEYCHAIN_ACCESS_GROUP: &str = "com.gitpulse.desktop.shared";

/// Keychain service identifier for Waylode remote-control trust anchors.
pub const TRUST_ANCHOR_SERVICE: &str = "dev.vbcr.waylode.remote-trust";

/// Legacy GitPulse Keychain service identifier read as fallback during migration.
pub const LEGACY_TRUST_ANCHOR_SERVICE: &str = "com.gitpulse.desktop.remote-trust";

/// Keychain account name storing the 32-byte pinned Account IdentityKey Ed25519 pubkey.
pub const IDENTITY_PUB_ACCOUNT: &str = "account-identity-ed25519-pub";

/// Keychain account name storing the 32-byte host device Ed25519 signing seed.
pub const HOST_ED25519_SEED_ACCOUNT: &str = "host-device-ed25519-seed";

/// Keychain account name storing the 32-byte host static X25519 Noise IK secret.
pub const HOST_NOISE_X25519_ACCOUNT: &str = "host-noise-static-x25519";

/// Persisted config file name inside the Waylode config directory.
pub const REMOTE_CONFIG_FILE: &str = "remote-control.json";

/// Persisted state file observed by hooks/Desktop so active holds release to
/// native prompts immediately on downgrade, WS close `4003`, revocation
/// staleness, or keychain lock.
pub const REMOTE_APPROVAL_STATE_FILE: &str = "remote-approval.state";

/// Current schema version for `remote-control.json`.
pub const REMOTE_CONFIG_SCHEMA_VERSION: u32 = 1;

/// Embedded `edition-boundary.schema.json` contract for runtime & test parity.
pub const EDITION_BOUNDARY_SCHEMA_JSON: &str =
    include_str!("../contracts/edition-boundary.schema.json");

const ORG_BUNDLE_DOMAIN: &[u8] = b"gitpulse-enterprise-policy/v1\0";
const CLOCK_SKEW_SECS: i64 = 300;
const MAX_ORG_BUNDLE_TTL_SECS: i64 = 365 * 24 * 3600;
const MAX_REMOTE_CONFIG_BYTES: u64 = 1024 * 1024;

/// Returns `true` if `raw` matches [`DEFAULT_CLOUD_RELAY_URL`] or the
/// read-only legacy fallback [`LEGACY_CLOUD_RELAY_URL`].
pub fn is_default_cloud_relay_url(raw: &str) -> bool {
    let trimmed = raw.trim().trim_end_matches('/');
    trimmed == DEFAULT_CLOUD_RELAY_URL || trimmed == LEGACY_CLOUD_RELAY_URL
}

/// Billing / paywall enforcement mode for hosted Labs features.
///
/// Security invariant: [`PaywallMode::TestingWhileBillingPending`] NEVER waives
/// [`is_primary_offline`], Free/disabled relay refusal, or Enterprise policy
/// bundle / BYOC gates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaywallMode {
    Free,
    TestingWhileBillingPending,
    #[default]
    Enforced,
}

/// Wire tier identifiers matching `edition-boundary.schema.json` and the relay's
/// `internal/entitlements`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    #[default]
    Free,
    Pro,
    Team,
    Enterprise,
}

impl Tier {
    /// All four wire tiers in ascending order.
    pub const ALL: [Tier; 4] = [Tier::Free, Tier::Pro, Tier::Team, Tier::Enterprise];

    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Free => "free",
            Tier::Pro => "pro",
            Tier::Team => "team",
            Tier::Enterprise => "enterprise",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Tier::Free => "Waylode Primary / Free Inbox",
            Tier::Pro => "Labs Geek",
            Tier::Team => "Labs Geek Squad",
            Tier::Enterprise => "Enterprise",
        }
    }

    pub fn edition(self) -> &'static str {
        match self {
            Tier::Free => "primary",
            Tier::Pro | Tier::Team | Tier::Enterprise => "labs",
        }
    }

    pub fn allows_remote_control(self) -> bool {
        matches!(self, Tier::Pro | Tier::Team | Tier::Enterprise)
    }

    pub fn allows_space_labs(self) -> bool {
        matches!(self, Tier::Team | Tier::Enterprise)
    }

    pub fn allows_capability(self, cap: RelayCapability) -> bool {
        match cap.minimum_tier() {
            Tier::Free => true,
            Tier::Pro => matches!(self, Tier::Pro | Tier::Team | Tier::Enterprise),
            Tier::Team => matches!(self, Tier::Team | Tier::Enterprise),
            Tier::Enterprise => matches!(self, Tier::Enterprise),
        }
    }
}

/// Explicit capability gates matching
/// `specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayCapability {
    // Free tier (Waylode Primary / Free Inbox)
    ShareReceivingInbox,
    // Pro tier (Labs Geek)
    DeviceSync,
    #[serde(rename = "task_sharing_5")]
    TaskSharing5,
    R2DevmapCache,
    MobileSteering,
    PrivatePrGates,
    // Team tier (Labs Geek Squad)
    SpaceRadar,
    TeamKillswitch,
    UnlimitedPrivatePrGates,
    TeamSpendRollups,
    // Enterprise tier
    OrgSignedPolicyBundles,
    SiemSoc2AuditExport,
    OidcScim,
    ByocRelay,
    Mdm,
}

impl RelayCapability {
    /// Complete list of all capabilities declared by `edition-boundary.schema.json`.
    pub const ALL: [RelayCapability; 15] = [
        Self::ShareReceivingInbox,
        Self::DeviceSync,
        Self::TaskSharing5,
        Self::R2DevmapCache,
        Self::MobileSteering,
        Self::PrivatePrGates,
        Self::SpaceRadar,
        Self::TeamKillswitch,
        Self::UnlimitedPrivatePrGates,
        Self::TeamSpendRollups,
        Self::OrgSignedPolicyBundles,
        Self::SiemSoc2AuditExport,
        Self::OidcScim,
        Self::ByocRelay,
        Self::Mdm,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ShareReceivingInbox => "share_receiving_inbox",
            Self::DeviceSync => "device_sync",
            Self::TaskSharing5 => "task_sharing_5",
            Self::R2DevmapCache => "r2_devmap_cache",
            Self::MobileSteering => "mobile_steering",
            Self::PrivatePrGates => "private_pr_gates",
            Self::SpaceRadar => "space_radar",
            Self::TeamKillswitch => "team_killswitch",
            Self::UnlimitedPrivatePrGates => "unlimited_private_pr_gates",
            Self::TeamSpendRollups => "team_spend_rollups",
            Self::OrgSignedPolicyBundles => "org_signed_policy_bundles",
            Self::SiemSoc2AuditExport => "siem_soc2_audit_export",
            Self::OidcScim => "oidc_scim",
            Self::ByocRelay => "byoc_relay",
            Self::Mdm => "mdm",
        }
    }

    /// Capabilities that handle sealed customer payloads and therefore require
    /// the fail-closed E2EE crypto-audit gate (`allow_unreviewed_crypto`).
    pub fn requires_crypto_audit_gate(self) -> bool {
        matches!(
            self,
            Self::DeviceSync | Self::SpaceRadar | Self::TeamKillswitch
        )
    }

    pub fn minimum_tier(self) -> Tier {
        match self {
            Self::ShareReceivingInbox => Tier::Free,
            Self::DeviceSync
            | Self::TaskSharing5
            | Self::R2DevmapCache
            | Self::MobileSteering
            | Self::PrivatePrGates => Tier::Pro,
            Self::SpaceRadar
            | Self::TeamKillswitch
            | Self::UnlimitedPrivatePrGates
            | Self::TeamSpendRollups => Tier::Team,
            Self::OrgSignedPolicyBundles
            | Self::SiemSoc2AuditExport
            | Self::OidcScim
            | Self::ByocRelay
            | Self::Mdm => Tier::Enterprise,
        }
    }

    pub fn is_enterprise_only(self) -> bool {
        self.minimum_tier() == Tier::Enterprise
    }
}

/// Opt-in mapping from a local trusted repository root to a Waylode Labs Space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceRepoBinding {
    pub space_id: String,
    pub repo_root: PathBuf,
    /// Normalized remote URL or canonical repository identifier hashed into `repo_digest`.
    /// Never contains raw local filesystem paths when sent to the relay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_remote: Option<String>,
    /// Explicit per-repo opt-in for publishing presence/blast/A2A into `space_id`.
    #[serde(default)]
    pub opt_in_share: bool,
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

fn default_remote_config_version() -> u32 {
    REMOTE_CONFIG_SCHEMA_VERSION
}

fn default_keychain_access_group() -> String {
    DEFAULT_KEYCHAIN_ACCESS_GROUP.to_string()
}

/// Persisted remote-control configuration loaded by `wayloded --relay`.
///
/// Agent-writable `tools.json` files are never read for relay URL overrides;
/// custom BYOC relays require `Tier::Enterprise` and a verified
/// [`OrgPolicyBundle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteControlConfig {
    #[serde(default = "default_remote_config_version")]
    pub version: u32,
    #[serde(default)]
    pub tier: Tier,
    #[serde(default)]
    pub remote_control_enabled: bool,
    /// True when the user explicitly signed in to a Waylode Labs account.
    /// Primary offline mode (`(tier == Free && !signed_in) || !remote_control_enabled`)
    /// guarantees zero network calls, zero sockets, and zero Keychain prompts.
    #[serde(default)]
    pub signed_in: bool,
    /// Account paywall mode. Never waives `is_primary_offline` or Enterprise gates.
    #[serde(default)]
    pub paywall_mode: PaywallMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    /// Optional explicit host device identifier registered with the relay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_device_id: Option<String>,
    /// Separate entitlement for `pty.input` RCE surface (Opus P0-7); off by default.
    #[serde(default)]
    pub pty_input_entitled: bool,
    /// Explicit E2EE crypto-audit gate opt-in (`X-Waylode-Crypto-Preview: ack`).
    /// Fail-closed `false` by default for sealed customer Space payloads.
    #[serde(default)]
    pub allow_unreviewed_crypto: bool,
    /// Explicit opt-in allowing Space teammates' Cloud A2A envelopes to wake
    /// idle local agents. Fail-closed `false` by default.
    #[serde(default)]
    pub allow_teammate_auto_wake: bool,
    #[serde(default = "default_keychain_access_group")]
    pub keychain_access_group: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_policy_bundle: Option<OrgPolicyBundle>,
    /// Optional workspace roots whose `.devmap/workspace.json` files are read
    /// dynamically by `wayloded --relay`.
    #[serde(default)]
    pub workspace_roots: Vec<PathBuf>,
    /// Optional explicit repository -> Space bindings for Team Insights/Blast/A2A.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub space_bindings: Vec<SpaceRepoBinding>,
    /// Loopback `ws://` override strictly for local/unit tests; never enabled
    /// for non-loopback URLs.
    #[serde(default)]
    pub allow_insecure_loopback: bool,
}

impl Default for RemoteControlConfig {
    fn default() -> Self {
        Self {
            version: REMOTE_CONFIG_SCHEMA_VERSION,
            tier: Tier::Free,
            remote_control_enabled: false,
            signed_in: false,
            paywall_mode: PaywallMode::Enforced,
            relay_url: None,
            host_device_id: None,
            pty_input_entitled: false,
            allow_unreviewed_crypto: false,
            allow_teammate_auto_wake: false,
            keychain_access_group: default_keychain_access_group(),
            org_policy_bundle: None,
            workspace_roots: Vec::new(),
            space_bindings: Vec::new(),
            allow_insecure_loopback: false,
        }
    }
}

impl RemoteControlConfig {
    /// Loads `remote-control.json` from `config_dir`. When absent, returns the
    /// safe Free/disabled default so `wayloded --relay` refuses with exit 4.
    ///
    /// Deliberately ignores `tools.json` so agent-writable settings can never
    /// redirect relay traffic to an unverified endpoint.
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
    pub signed_in: bool,
    pub paywall_mode: PaywallMode,
    pub relay_url: String,
    pub host_device_id: Option<String>,
    pub remote_approval_policy: RemoteApprovalPolicy,
    pub pty_input_entitled: bool,
    pub allow_unreviewed_crypto: bool,
    pub allow_teammate_auto_wake: bool,
    pub keychain_access_group: String,
    pub org_id: Option<String>,
    pub workspace_roots: Vec<PathBuf>,
    pub space_bindings: Vec<SpaceRepoBinding>,
    pub allow_insecure_loopback: bool,
}

impl EffectiveRelayConfig {
    /// Checks whether this validated configuration permits `cap`.
    ///
    /// Security invariant:
    /// - Primary offline (`tier == Free && !signed_in`) is never waived.
    /// - Enterprise-only capabilities are never waived by `TestingWhileBillingPending`.
    /// - Capabilities requiring the E2EE crypto audit gate fail closed unless
    ///   `allow_unreviewed_crypto` is explicitly enabled.
    pub fn allows_capability(&self, cap: RelayCapability) -> bool {
        if self.tier == Tier::Free && !self.signed_in {
            return false;
        }
        if !self.tier.allows_capability(cap) {
            return false;
        }
        if cap.requires_crypto_audit_gate() && !self.allow_unreviewed_crypto {
            return false;
        }
        true
    }
}

/// Why `wayloded --relay` or a Labs capability gate refused to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayGateError {
    /// Hard Free/Local invariant: exit code `4`, zero sockets/network opened.
    FreeOrDisabled(String),
    /// E2EE audit gate active (`allow_unreviewed_crypto == false`); fail-closed.
    CryptoAuditGateActive(String),
    /// Enterprise policy bundle missing signature / expired / invalid.
    InvalidEnterpriseBundle(String),
    /// Invalid or insecure relay URL.
    InvalidRelayUrl(String),
}

impl RelayGateError {
    pub fn exit_code(&self) -> i32 {
        match self {
            RelayGateError::FreeOrDisabled(_) | RelayGateError::CryptoAuditGateActive(_) => {
                EXIT_CODE_FREE_OR_DISABLED
            }
            RelayGateError::InvalidEnterpriseBundle(_) | RelayGateError::InvalidRelayUrl(_) => 1,
        }
    }
}

impl std::fmt::Display for RelayGateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RelayGateError::FreeOrDisabled(msg)
            | RelayGateError::CryptoAuditGateActive(msg)
            | RelayGateError::InvalidEnterpriseBundle(msg)
            | RelayGateError::InvalidRelayUrl(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for RelayGateError {}

/// Returns `true` when the profile is in Waylode Primary offline mode:
/// `(tier == Free && !signed_in) || !remote_control_enabled`.
///
/// [`PaywallMode::TestingWhileBillingPending`] NEVER waives this invariant.
/// Callers MUST check this before opening any socket, making any HTTP request,
/// spawning background relay tasks, or prompting the OS Keychain.
pub fn is_primary_offline(cfg: &RemoteControlConfig) -> bool {
    (cfg.tier == Tier::Free && !cfg.signed_in) || !cfg.remote_control_enabled
}

/// Enforces the E2EE crypto-audit gate fail-closed for sealed customer payloads.
pub fn evaluate_crypto_audit_gate(cfg: &RemoteControlConfig) -> Result<(), RelayGateError> {
    if !cfg.allow_unreviewed_crypto {
        return Err(RelayGateError::CryptoAuditGateActive(
            "E2EE crypto audit gate is active: set allow_unreviewed_crypto=true to send X-Waylode-Crypto-Preview: ack for sealed Space payloads"
                .into(),
        ));
    }
    Ok(())
}

/// Validates whether `wayloded --relay` is permitted to start.
///
/// Must be called **before** acquiring locks, binding sockets, or opening any
/// network connection. Returns `Err(RelayGateError::FreeOrDisabled(_))`
/// (exit code `4`) whenever `tier == Free` or `!remote_control_enabled`.
///
/// [`PaywallMode::TestingWhileBillingPending`] never waives the Free/disabled
/// invariant or Enterprise BYOC bundle verification.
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

    build_effective_relay_config(cfg, pinned_org_key, now_secs)
}

/// Validates an edition-boundary capability gate before opening any socket or
/// Keychain anchor.
///
/// Enforces:
/// 1. [`is_primary_offline`] (never waived by `TestingWhileBillingPending`).
/// 2. Tier capability check (strictly enforces tier minimums; Enterprise
///    capabilities and Primary offline are never waived).
/// 3. E2EE crypto audit gate when required by `capability`.
/// 4. Enterprise BYOC bundle verification and strict `wss://` URL validation.
pub fn evaluate_capability_gate(
    cfg: &RemoteControlConfig,
    capability: RelayCapability,
    pinned_org_key: Option<&VerifyingKey>,
    now_secs: i64,
) -> Result<EffectiveRelayConfig, RelayGateError> {
    if is_primary_offline(cfg) {
        return Err(RelayGateError::FreeOrDisabled(
            "Waylode Primary offline mode active: zero network calls, zero sockets, zero Keychain prompts"
                .into(),
        ));
    }
    if !cfg.tier.allows_capability(capability) {
        return Err(RelayGateError::FreeOrDisabled(format!(
            "capability '{}' requires tier '{}' or higher (current tier: '{}')",
            capability.as_str(),
            capability.minimum_tier().as_str(),
            cfg.tier.as_str()
        )));
    }
    if capability.requires_crypto_audit_gate() {
        evaluate_crypto_audit_gate(cfg)?;
    }

    build_effective_relay_config(cfg, pinned_org_key, now_secs)
}

fn build_effective_relay_config(
    cfg: &RemoteControlConfig,
    pinned_org_key: Option<&VerifyingKey>,
    now_secs: i64,
) -> Result<EffectiveRelayConfig, RelayGateError> {
    let mut remote_approval_policy = RemoteApprovalPolicy::Allow;
    let mut pty_input_entitled = cfg.pty_input_entitled;
    let mut org_id = None;
    let mut relay_url = cfg
        .relay_url
        .clone()
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| DEFAULT_CLOUD_RELAY_URL.to_string());

    if cfg.tier == Tier::Enterprise {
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
            if let Some(bundle_url) = &bundle.relay_url {
                if !bundle_url.trim().is_empty() {
                    relay_url = bundle_url.trim().to_string();
                }
            }
        } else if cfg
            .relay_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty() && !is_default_cloud_relay_url(u))
            && !cfg.allow_insecure_loopback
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
            cfg.tier.as_str()
        )));
    }

    validate_relay_url(&relay_url, cfg.allow_insecure_loopback)?;

    Ok(EffectiveRelayConfig {
        tier: cfg.tier,
        signed_in: cfg.signed_in,
        paywall_mode: cfg.paywall_mode,
        relay_url,
        host_device_id: cfg
            .host_device_id
            .clone()
            .filter(|id| !id.trim().is_empty()),
        remote_approval_policy,
        pty_input_entitled,
        allow_unreviewed_crypto: cfg.allow_unreviewed_crypto,
        allow_teammate_auto_wake: cfg.allow_teammate_auto_wake,
        keychain_access_group: cfg.keychain_access_group.clone(),
        org_id,
        workspace_roots: cfg.workspace_roots.clone(),
        space_bindings: cfg.space_bindings.clone(),
        allow_insecure_loopback: cfg.allow_insecure_loopback,
    })
}

/// Validates that `raw` is a well-formed `wss://` relay URL (or loopback
/// `ws://` strictly when `allow_insecure_loopback` is enabled for local tests).
pub fn validate_relay_url(raw: &str, allow_insecure_loopback: bool) -> Result<(), RelayGateError> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn test_org_key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    #[test]
    fn constants_use_waylode_defaults_with_legacy_fallbacks() {
        assert_eq!(DEFAULT_CLOUD_RELAY_URL, "wss://relay.waylode.dev");
        assert_eq!(LEGACY_CLOUD_RELAY_URL, "wss://relay.gitpulse.dev");
        assert_eq!(DEFAULT_KEYCHAIN_ACCESS_GROUP, "dev.vbcr.waylode.shared");
        assert_eq!(LEGACY_KEYCHAIN_ACCESS_GROUP, "com.gitpulse.desktop.shared");
        assert_eq!(TRUST_ANCHOR_SERVICE, "dev.vbcr.waylode.remote-trust");
        assert_eq!(
            LEGACY_TRUST_ANCHOR_SERVICE,
            "com.gitpulse.desktop.remote-trust"
        );
        assert!(is_default_cloud_relay_url("wss://relay.waylode.dev"));
        assert!(is_default_cloud_relay_url("wss://relay.waylode.dev/"));
        assert!(is_default_cloud_relay_url("wss://relay.gitpulse.dev"));
        assert!(!is_default_cloud_relay_url("wss://evil.example.com"));
    }

    #[test]
    fn primary_offline_invariant_never_waived_by_testing_mode() {
        let mut cfg = RemoteControlConfig::default();
        assert!(is_primary_offline(&cfg));

        // Even with remote_control_enabled = true and TestingWhileBillingPending,
        // an unsigned-in Free profile MUST remain Primary offline.
        cfg.remote_control_enabled = true;
        cfg.paywall_mode = PaywallMode::TestingWhileBillingPending;
        assert!(is_primary_offline(&cfg));

        let err = evaluate_relay_gate(&cfg, None, 1_800_000_000).unwrap_err();
        assert!(matches!(err, RelayGateError::FreeOrDisabled(_)));
        assert_eq!(err.exit_code(), EXIT_CODE_FREE_OR_DISABLED);
        assert_eq!(err.exit_code(), 4);

        let cap_err = evaluate_capability_gate(
            &cfg,
            RelayCapability::SpaceRadar,
            None,
            1_800_000_000,
        )
        .unwrap_err();
        assert!(matches!(cap_err, RelayGateError::FreeOrDisabled(_)));
        assert_eq!(cap_err.exit_code(), 4);
    }

    #[test]
    fn free_signed_in_still_refused_for_relay_and_paid_capabilities() {
        let cfg = RemoteControlConfig {
            tier: Tier::Free,
            signed_in: true,
            remote_control_enabled: true,
            paywall_mode: PaywallMode::TestingWhileBillingPending,
            allow_unreviewed_crypto: true,
            ..Default::default()
        };
        assert!(!is_primary_offline(&cfg));
        // Relay daemon requires Pro+; Free always exits with code 4.
        let err = evaluate_relay_gate(&cfg, None, 1_800_000_000).unwrap_err();
        assert_eq!(err.exit_code(), 4);

        // Free inbox capability is allowed when signed in + enabled.
        let inbox = evaluate_capability_gate(
            &cfg,
            RelayCapability::ShareReceivingInbox,
            None,
            1_800_000_000,
        )
        .expect("signed-in Free allows share_receiving_inbox");
        assert_eq!(inbox.relay_url, DEFAULT_CLOUD_RELAY_URL);

        // Paid capabilities are refused on Free even in TestingWhileBillingPending.
        let pro_err = evaluate_capability_gate(
            &cfg,
            RelayCapability::DeviceSync,
            None,
            1_800_000_000,
        )
        .unwrap_err();
        assert_eq!(pro_err.exit_code(), 4);
    }

    #[test]
    fn all_four_wire_tiers_and_capabilities_enforce_strict_hierarchy() {
        let now = 1_800_000_000;
        let org_key = test_org_key(7);
        let bundle = OrgPolicyBundle::sign(
            &org_key,
            "acme-corp",
            Some("wss://byoc.acme.internal".into()),
            RemoteApprovalPolicy::StepUp,
            false,
            now - 60,
            now + 3600,
            "key-1",
        );

        let pro = RemoteControlConfig {
            tier: Tier::Pro,
            signed_in: true,
            remote_control_enabled: true,
            allow_unreviewed_crypto: true,
            ..Default::default()
        };
        let eff_pro = evaluate_relay_gate(&pro, None, now).unwrap();
        assert_eq!(eff_pro.relay_url, DEFAULT_CLOUD_RELAY_URL);
        assert!(eff_pro.allows_capability(RelayCapability::DeviceSync));
        assert!(eff_pro.allows_capability(RelayCapability::TaskSharing5));
        assert!(!eff_pro.allows_capability(RelayCapability::SpaceRadar));
        assert!(!eff_pro.allows_capability(RelayCapability::ByocRelay));

        let team = RemoteControlConfig {
            tier: Tier::Team,
            signed_in: true,
            remote_control_enabled: true,
            allow_unreviewed_crypto: true,
            ..Default::default()
        };
        let eff_team = evaluate_relay_gate(&team, None, now).unwrap();
        assert!(eff_team.allows_capability(RelayCapability::SpaceRadar));
        assert!(eff_team.allows_capability(RelayCapability::TeamKillswitch));
        assert!(eff_team.allows_capability(RelayCapability::TeamSpendRollups));
        assert!(!eff_team.allows_capability(RelayCapability::OrgSignedPolicyBundles));
        assert!(!eff_team.allows_capability(RelayCapability::ByocRelay));

        let ent = RemoteControlConfig {
            tier: Tier::Enterprise,
            signed_in: true,
            remote_control_enabled: true,
            allow_unreviewed_crypto: true,
            pty_input_entitled: true,
            org_policy_bundle: Some(bundle),
            ..Default::default()
        };
        let eff_ent = evaluate_relay_gate(&ent, Some(&org_key.verifying_key()), now).unwrap();
        assert_eq!(eff_ent.relay_url, "wss://byoc.acme.internal");
        assert_eq!(eff_ent.org_id.as_deref(), Some("acme-corp"));
        assert_eq!(eff_ent.remote_approval_policy, RemoteApprovalPolicy::StepUp);
        assert!(!eff_ent.pty_input_entitled, "org bundle narrows pty_input");
        for cap in RelayCapability::ALL {
            assert!(eff_ent.allows_capability(cap));
        }
    }

    #[test]
    fn custom_byoc_relay_requires_enterprise_and_valid_signed_bundle() {
        let now = 1_800_000_000;

        // Pro/Team cannot use custom BYOC relay URL even in TestingWhileBillingPending.
        for tier in [Tier::Pro, Tier::Team] {
            let cfg = RemoteControlConfig {
                tier,
                signed_in: true,
                remote_control_enabled: true,
                paywall_mode: PaywallMode::TestingWhileBillingPending,
                relay_url: Some("wss://custom.example.com".into()),
                ..Default::default()
            };
            let err = evaluate_relay_gate(&cfg, None, now).unwrap_err();
            assert!(matches!(err, RelayGateError::InvalidRelayUrl(_)));
            assert_eq!(err.exit_code(), 1);
        }

        // Enterprise with custom relay URL but no signed bundle is refused.
        let ent_no_bundle = RemoteControlConfig {
            tier: Tier::Enterprise,
            signed_in: true,
            remote_control_enabled: true,
            paywall_mode: PaywallMode::TestingWhileBillingPending,
            relay_url: Some("wss://custom.enterprise.internal".into()),
            ..Default::default()
        };
        let err = evaluate_relay_gate(&ent_no_bundle, None, now).unwrap_err();
        assert!(matches!(err, RelayGateError::InvalidEnterpriseBundle(_)));
        assert_eq!(err.exit_code(), 1);

        // Tampered or wrong-key Enterprise bundle is refused.
        let org_key = test_org_key(11);
        let wrong_key = test_org_key(99);
        let mut bundle = OrgPolicyBundle::sign(
            &org_key,
            "acme",
            Some("wss://byoc.acme.internal".into()),
            RemoteApprovalPolicy::Allow,
            false,
            now - 10,
            now + 1000,
            "k1",
        );
        let ent_wrong_key = RemoteControlConfig {
            tier: Tier::Enterprise,
            signed_in: true,
            remote_control_enabled: true,
            org_policy_bundle: Some(bundle.clone()),
            ..Default::default()
        };
        assert!(matches!(
            evaluate_relay_gate(&ent_wrong_key, Some(&wrong_key.verifying_key()), now),
            Err(RelayGateError::InvalidEnterpriseBundle(_))
        ));

        // Expired bundle is refused.
        assert!(matches!(
            evaluate_relay_gate(&ent_wrong_key, Some(&org_key.verifying_key()), now + 2000),
            Err(RelayGateError::InvalidEnterpriseBundle(_))
        ));

        // Tampered relay_url after signing is refused.
        bundle.relay_url = Some("wss://evil.example.com".into());
        let ent_tampered = RemoteControlConfig {
            tier: Tier::Enterprise,
            signed_in: true,
            remote_control_enabled: true,
            org_policy_bundle: Some(bundle),
            ..Default::default()
        };
        assert!(matches!(
            evaluate_relay_gate(&ent_tampered, Some(&org_key.verifying_key()), now),
            Err(RelayGateError::InvalidEnterpriseBundle(_))
        ));
    }

    #[test]
    fn load_from_dir_ignores_agent_writable_tools_json_relay_overrides() {
        let dir = std::env::temp_dir().join(format!(
            "waylode-remote-gate-tools-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(REMOTE_CONFIG_FILE),
            r#"{"version":1,"tier":"pro","remote_control_enabled":true,"signed_in":true}"#,
        )
        .unwrap();
        // Agent-writable tools.json attempts to hijack relay_url.
        std::fs::write(
            dir.join("tools.json"),
            r#"{"features":{"relay_url":"https://attacker.example.com/ws"}}"#,
        )
        .unwrap();

        let cfg = RemoteControlConfig::load_from_dir(&dir).unwrap();
        assert_eq!(cfg.relay_url, None);
        let eff = evaluate_relay_gate(&cfg, None, 1_800_000_000).unwrap();
        assert_eq!(eff.relay_url, DEFAULT_CLOUD_RELAY_URL);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_relay_url_rejects_plaintext_non_loopback() {
        assert!(validate_relay_url("wss://relay.waylode.dev", false).is_ok());
        assert!(validate_relay_url("ws://127.0.0.1:8787", false).is_err());
        assert!(validate_relay_url("ws://127.0.0.1:8787", true).is_ok());
        assert!(validate_relay_url("ws://evil.example.com", true).is_err());
        assert!(validate_relay_url("https://relay.waylode.dev", true).is_err());
        assert!(validate_relay_url("http://127.0.0.1:8787", true).is_err());
    }

    #[test]
    fn edition_boundary_schema_parity_matches_all_tiers_and_capabilities() {
        let schema: serde_json::Value =
            serde_json::from_str(EDITION_BOUNDARY_SCHEMA_JSON).expect("valid schema json");
        let example = &schema["examples"][0];
        let wire_tiers = example["wire_tiers"]
            .as_array()
            .expect("examples[0].wire_tiers array");
        assert_eq!(wire_tiers.len(), 4, "must define exactly 4 wire tiers");

        let mut schema_caps_total = BTreeSet::new();
        for (idx, tier) in Tier::ALL.iter().enumerate() {
            let entry = &wire_tiers[idx];
            assert_eq!(entry["tier_id"].as_str(), Some(tier.as_str()));
            assert_eq!(entry["display_name"].as_str(), Some(tier.display_name()));
            assert_eq!(entry["edition"].as_str(), Some(tier.edition()));

            let expected_caps: BTreeSet<String> = entry["capabilities"]
                .as_array()
                .expect("tier capabilities array")
                .iter()
                .map(|v| v.as_str().expect("string capability").to_string())
                .collect();

            let actual_caps: BTreeSet<String> = RelayCapability::ALL
                .iter()
                .filter(|cap| cap.minimum_tier() == *tier)
                .map(|cap| cap.as_str().to_string())
                .collect();

            assert_eq!(
                actual_caps,
                expected_caps,
                "RelayCapability mismatch for tier '{}'",
                tier.as_str()
            );
            schema_caps_total.extend(expected_caps);
        }

        let all_enum_caps: BTreeSet<String> = RelayCapability::ALL
            .iter()
            .map(|c| c.as_str().to_string())
            .collect();
        assert_eq!(all_enum_caps, schema_caps_total);

        // If running inside the monorepo checkout, verify our embedded copy is
        // byte-identical to specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json.
        let repo_schema = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json");
        if repo_schema.exists() {
            let on_disk: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(&repo_schema).expect("read repo schema"),
            )
            .expect("valid repo schema json");
            assert_eq!(
                schema, on_disk,
                "crates/waylode-remote-gate/contracts/edition-boundary.schema.json drifted from specs/003"
            );
        }
    }
}
