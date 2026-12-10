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

const ORG_BUNDLE_DOMAIN: &[u8] = b"gitpulse-enterprise-policy/v2\0";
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
        match cap {
            RelayCapability::ShareReceivingInbox => true,
            RelayCapability::DeviceSync
            | RelayCapability::TaskSharing
            | RelayCapability::R2DevmapCache
            | RelayCapability::MobileSteering
            | RelayCapability::PrivatePrGates => {
                matches!(self, Tier::Pro | Tier::Team | Tier::Enterprise)
            }
            RelayCapability::SpaceRadar
            | RelayCapability::TeamPresence
            | RelayCapability::TeamBlast
            | RelayCapability::CloudA2a
            | RelayCapability::TeamKillswitch
            | RelayCapability::UnlimitedPrivatePrGates
            | RelayCapability::TeamSpendRollups => {
                matches!(self, Tier::Team | Tier::Enterprise)
            }
            RelayCapability::OrgSignedPolicyBundles
            | RelayCapability::SiemSoc2AuditExport
            | RelayCapability::OidcScim
            | RelayCapability::ByocRelay
            | RelayCapability::Mdm => matches!(self, Tier::Enterprise),
        }
    }
}

/// Explicit capability gates matching
/// `specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json`.
///
/// `TeamPresence`, `TeamBlast` and `CloudA2a` are host-side gates the schema
/// example does not list (see the parity test's documented exceptions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelayCapability {
    ShareReceivingInbox,
    DeviceSync,
    TaskSharing,
    R2DevmapCache,
    MobileSteering,
    PrivatePrGates,
    SpaceRadar,
    TeamPresence,
    TeamBlast,
    CloudA2a,
    TeamKillswitch,
    UnlimitedPrivatePrGates,
    TeamSpendRollups,
    OrgSignedPolicyBundles,
    SiemSoc2AuditExport,
    OidcScim,
    ByocRelay,
    Mdm,
}

impl RelayCapability {
    /// All capability variants in wire-tier order.
    pub const ALL: &'static [Self] = &[
        Self::ShareReceivingInbox,
        Self::DeviceSync,
        Self::TaskSharing,
        Self::R2DevmapCache,
        Self::MobileSteering,
        Self::PrivatePrGates,
        Self::SpaceRadar,
        Self::TeamPresence,
        Self::TeamBlast,
        Self::CloudA2a,
        Self::TeamKillswitch,
        Self::UnlimitedPrivatePrGates,
        Self::TeamSpendRollups,
        Self::OrgSignedPolicyBundles,
        Self::SiemSoc2AuditExport,
        Self::OidcScim,
        Self::ByocRelay,
        Self::Mdm,
    ];

    pub const ENTERPRISE: &'static [Self] = &[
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
            Self::TaskSharing => "task_sharing_5",
            Self::R2DevmapCache => "r2_devmap_cache",
            Self::MobileSteering => "mobile_steering",
            Self::PrivatePrGates => "private_pr_gates",
            Self::SpaceRadar => "space_radar",
            Self::TeamPresence => "team_presence",
            Self::TeamBlast => "team_blast",
            Self::CloudA2a => "cloud_a2a",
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

    pub fn requires_crypto_audit_gate(self) -> bool {
        matches!(
            self,
            Self::DeviceSync
                | Self::SpaceRadar
                | Self::TeamPresence
                | Self::TeamBlast
                | Self::CloudA2a
                | Self::TeamKillswitch
        )
    }

    pub fn minimum_tier(self) -> Tier {
        match self {
            Self::ShareReceivingInbox => Tier::Free,
            Self::DeviceSync
            | Self::TaskSharing
            | Self::R2DevmapCache
            | Self::MobileSteering
            | Self::PrivatePrGates => Tier::Pro,
            Self::SpaceRadar
            | Self::TeamPresence
            | Self::TeamBlast
            | Self::CloudA2a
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
}


/// Supported host-direct BYOC SIEM sink connector types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SiemSinkKind {
    /// HTTPS JSON webhook (e.g., Splunk HEC, Datadog, Panther, custom collector).
    Webhook,
    /// RFC 5424 Syslog over TLS (`tls://host:port` or `syslog+tls://host:port`).
    SyslogTls,
    /// S3-compatible bucket upload over HTTPS.
    S3,
}

impl SiemSinkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Webhook => "webhook",
            Self::SyslogTls => "syslog_tls",
            Self::S3 => "s3",
        }
    }
}

/// An org-signed SIEM sink destination permitted by an [`OrgPolicyBundle`].
///
/// The host refuses any sink endpoint that is not present in the verified
/// bundle's `allowed_siem_sinks` list, as well as any plaintext HTTP/TCP/UDP
/// endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiemSinkDescriptor {
    /// Stable sink identifier (alphanumeric, `-`, `_`, `.`, 1..=64 chars).
    pub id: String,
    pub kind: SiemSinkKind,
    /// HTTPS URL (`https://...`) for Webhook/S3, or TLS endpoint (`tls://host:port` / `syslog+tls://host:port`) for SyslogTls.
    pub endpoint: String,
    /// Optional lowercase 64-hex SHA-256 leaf TLS certificate pin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_cert_pin_sha256: Option<String>,
}

/// Validates a SIEM sink descriptor's ID, endpoint TLS scheme, and optional SHA-256 cert pin.
pub fn validate_siem_sink_descriptor(sink: &SiemSinkDescriptor) -> Result<(), String> {
    let id = sink.id.trim();
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!("invalid SIEM sink id {:?}", sink.id));
    }
    let raw_endpoint = sink.endpoint.trim();
    if raw_endpoint.is_empty() || raw_endpoint.len() > 1024 {
        return Err(format!(
            "SIEM sink '{}' has empty or oversized endpoint",
            id
        ));
    }
    let parsed = url::Url::parse(raw_endpoint)
        .map_err(|e| format!("SIEM sink '{}' has invalid endpoint URL: {e}", id))?;
    if parsed.host_str().is_none() {
        return Err(format!("SIEM sink '{}' endpoint must include a host", id));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!(
            "SIEM sink '{}' endpoint must not embed credentials; store secrets in OS Keychain",
            id
        ));
    }
    match sink.kind {
        SiemSinkKind::Webhook | SiemSinkKind::S3 => {
            if parsed.scheme() != "https" {
                return Err(format!(
                    "SIEM sink '{}' ({}) refuses non-HTTPS scheme '{}://'",
                    id,
                    sink.kind.as_str(),
                    parsed.scheme()
                ));
            }
        }
        SiemSinkKind::SyslogTls => {
            if !matches!(parsed.scheme(), "tls" | "syslog+tls") {
                return Err(format!(
                    "SIEM sink '{}' (syslog_tls) requires tls:// or syslog+tls:// (got '{}://')",
                    id,
                    parsed.scheme()
                ));
            }
            if parsed.port().is_none() {
                return Err(format!(
                    "SIEM sink '{}' (syslog_tls) endpoint must specify an explicit port (e.g. :6514)",
                    id
                ));
            }
        }
    }
    if let Some(pin) = sink.tls_cert_pin_sha256.as_deref() {
        let trimmed = pin.trim();
        if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "SIEM sink '{}' tls_cert_pin_sha256 must be 64 hex characters",
                id
            ));
        }
    }
    Ok(())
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
    /// Optional org-signed allowlist of host-direct SIEM sink destinations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_siem_sinks: Vec<SiemSinkDescriptor>,
    /// Base64-encoded 64-byte Ed25519 signature over canonical bundle payload.
    pub sig_ed25519_b64: String,
}

impl OrgPolicyBundle {
    /// Canonical domain-separated bytes signed by the organization's Ed25519 key.
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut hasher = Sha256::new();
        hasher.update(ORG_BUNDLE_DOMAIN);
        let policy = match self.remote_approval {
            RemoteApprovalPolicy::Allow => "allow",
            RemoteApprovalPolicy::StepUp => "step_up",
            RemoteApprovalPolicy::Deny => "deny",
        };
        let mut map = serde_json::Map::with_capacity(8);
        map.insert(
            "allow_pty_input".to_string(),
            serde_json::Value::Bool(self.allow_pty_input),
        );
        map.insert(
            "expires_at".to_string(),
            serde_json::Value::from(self.expires_at),
        );
        map.insert(
            "issued_at".to_string(),
            serde_json::Value::from(self.issued_at),
        );
        map.insert(
            "key_id".to_string(),
            serde_json::Value::String(self.key_id.clone()),
        );
        map.insert(
            "org_id".to_string(),
            serde_json::Value::String(self.org_id.clone()),
        );
        map.insert(
            "relay_url".to_string(),
            match &self.relay_url {
                Some(url) => serde_json::Value::String(url.clone()),
                None => serde_json::Value::Null,
            },
        );
        map.insert(
            "remote_approval".to_string(),
            serde_json::Value::String(policy.to_string()),
        );
        map.insert(
            "tier".to_string(),
            serde_json::Value::String(self.tier.as_str().to_string()),
        );
        // `allowed_siem_sinks` only enters the signed bytes when the list is
        // non-empty, so bundles signed without SIEM sinks still verify.
        if !self.allowed_siem_sinks.is_empty() {
            let sinks = self
                .allowed_siem_sinks
                .iter()
                .map(|sink| {
                    let mut entry = serde_json::Map::with_capacity(4);
                    entry.insert(
                        "endpoint".to_string(),
                        serde_json::Value::String(sink.endpoint.clone()),
                    );
                    entry.insert("id".to_string(), serde_json::Value::String(sink.id.clone()));
                    entry.insert(
                        "kind".to_string(),
                        serde_json::Value::String(sink.kind.as_str().to_string()),
                    );
                    entry.insert(
                        "tls_cert_pin_sha256".to_string(),
                        match &sink.tls_cert_pin_sha256 {
                            Some(pin) => serde_json::Value::String(pin.clone()),
                            None => serde_json::Value::Null,
                        },
                    );
                    serde_json::Value::Object(entry)
                })
                .collect();
            map.insert(
                "allowed_siem_sinks".to_string(),
                serde_json::Value::Array(sinks),
            );
        }
        let canonical =
            waylode_protocol::canonical::canonical_json_bytes(&serde_json::Value::Object(map))
                .expect("flat OrgPolicyBundle fields are always canonical JSON");
        hasher.update(&canonical);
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
        Self::sign_with_siem_sinks(
            signing_key,
            org_id,
            relay_url,
            remote_approval,
            allow_pty_input,
            issued_at,
            expires_at,
            key_id,
            Vec::new(),
        )
    }

    /// Creates and signs an offline Enterprise policy bundle with org-signed SIEM sinks.
    #[allow(clippy::too_many_arguments)]
    pub fn sign_with_siem_sinks(
        signing_key: &SigningKey,
        org_id: impl Into<String>,
        relay_url: Option<String>,
        remote_approval: RemoteApprovalPolicy,
        allow_pty_input: bool,
        issued_at: i64,
        expires_at: i64,
        key_id: impl Into<String>,
        allowed_siem_sinks: Vec<SiemSinkDescriptor>,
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
            allowed_siem_sinks,
            sig_ed25519_b64: String::new(),
        };
        let sig = signing_key.sign(&bundle.signing_bytes());
        bundle.sig_ed25519_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
        bundle
    }

    /// Returns the matching signed SIEM sink descriptor if `(kind, endpoint)` is allowlisted.
    pub fn find_allowed_siem_sink(
        &self,
        kind: SiemSinkKind,
        endpoint: &str,
    ) -> Option<&SiemSinkDescriptor> {
        let needle = endpoint.trim().trim_end_matches('/');
        self.allowed_siem_sinks
            .iter()
            .find(|s| s.kind == kind && s.endpoint.trim().trim_end_matches('/') == needle)
    }

    /// Verifies signature, tier, time window, and field sanity against a pinned
    /// organization Ed25519 verifying key.
    pub fn verify(&self, pinned_org_key: &VerifyingKey, now_secs: i64) -> Result<(), String> {
        if self.org_id.trim().is_empty()
            || self.org_id.len() > 128
            || self.org_id.chars().any(char::is_control)
        {
            return Err("enterprise policy bundle has invalid org_id".into());
        }
        if self.key_id.trim().is_empty()
            || self.key_id.len() > 128
            || self.key_id.chars().any(char::is_control)
        {
            return Err("enterprise policy bundle has invalid key_id".into());
        }
        if self
            .relay_url
            .as_deref()
            .is_some_and(|url| url.chars().any(char::is_control))
        {
            return Err("enterprise policy bundle has invalid relay_url".into());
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
        let mut seen_sink_ids = std::collections::HashSet::new();
        for sink in &self.allowed_siem_sinks {
            validate_siem_sink_descriptor(sink)?;
            if !seen_sink_ids.insert(sink.id.trim()) {
                return Err(format!(
                    "enterprise policy bundle contains duplicate SIEM sink id '{}'",
                    sink.id
                ));
            }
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

/// Unified Primary + Labs composite payload carried inside a decrypted
/// `SealedE2EEEnvelope`. Primary extracts `relay_policy` for `wayloded --relay`
/// without altering the existing offline [`OrgPolicyBundle`] struct.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompositeOrgPolicyPayload {
    #[serde(default)]
    pub execution_policy: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_policy: Option<OrgPolicyBundle>,
}

/// Extracts `relay_policy` from a composite policy bundle JSON payload.
/// Returns `Ok(None)` when the composite payload carries only `execution_policy`.
pub fn extract_relay_policy_from_composite(
    json_bytes: &[u8],
) -> Result<Option<OrgPolicyBundle>, String> {
    let payload: CompositeOrgPolicyPayload = serde_json::from_slice(json_bytes)
        .map_err(|e| format!("failed to parse composite policy bundle payload: {e}"))?;
    Ok(payload.relay_policy)
}

/// Parses either a standalone offline [`OrgPolicyBundle`] JSON document or a
/// unified [`CompositeOrgPolicyPayload`] carrying `relay_policy`.
pub fn parse_org_policy_bundle_or_composite(json_bytes: &[u8]) -> Result<OrgPolicyBundle, String> {
    let value: serde_json::Value = serde_json::from_slice(json_bytes)
        .map_err(|e| format!("failed to parse policy bundle JSON: {e}"))?;
    if value.get("execution_policy").is_some() || value.get("relay_policy").is_some() {
        let composite: CompositeOrgPolicyPayload = serde_json::from_value(value)
            .map_err(|e| format!("failed to parse composite policy bundle: {e}"))?;
        return composite.relay_policy.ok_or_else(|| {
            "composite policy bundle does not contain a relay_policy section".to_string()
        });
    }
    serde_json::from_value(value)
        .map_err(|e| format!("failed to parse offline OrgPolicyBundle: {e}"))
}

pub const REMOTE_CONFIG_SCHEMA_VERSION: u32 = 1;
const MAX_REMOTE_CONFIG_BYTES: u64 = 1024 * 1024;

fn default_remote_config_version() -> u32 {
    REMOTE_CONFIG_SCHEMA_VERSION
}

/// Fail-closed E2EE cryptography audit gate (constitution rule 4; `[T-11]` in
/// `specs/003-primary-and-labs-editions/tasks.md`).
///
/// Must remain `false` until external cryptography audit sign-off closes `[T-11]`.
pub const CRYPTO_AUDIT_APPROVED: bool = false;

/// Error returned when an E2EE secret-bundle operation is blocked by the
/// fail-closed cryptography audit gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CryptoAuditGateError {
    pub message: String,
}

impl std::fmt::Display for CryptoAuditGateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CryptoAuditGateError {}

/// Evaluates the local fail-closed crypto-audit gate for encrypted secret bundles.
///
/// Operates fully offline (`requires_sign_in: false`, zero relay calls).
/// Refuses bundle creation, decryption, and re-keying by default while
/// [`CRYPTO_AUDIT_APPROVED`] is `false` unless `allow_unreviewed_crypto` is
/// explicitly set for local audit/testing harnesses.
///
/// Distinct from [`evaluate_crypto_audit_gate`], which gates sealed relay
/// payloads on a [`RemoteControlConfig`].
pub fn evaluate_secret_bundle_crypto_audit_gate(
    allow_unreviewed_crypto: bool,
) -> Result<(), CryptoAuditGateError> {
    if CRYPTO_AUDIT_APPROVED || allow_unreviewed_crypto {
        Ok(())
    } else {
        Err(CryptoAuditGateError {
            message: "crypto_audit_gate_active: encrypted secret bundle operations are disabled \
                      until external cryptography audit sign-off closes [T-11]"
                .to_string(),
        })
    }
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
    /// True when the user explicitly signed in to a Waylode Labs account.
    /// Primary offline mode (`tier == Free && !signed_in` or `!remote_control_enabled`)
    /// guarantees zero network calls, zero sockets, and zero Keychain prompts.
    #[serde(default)]
    pub signed_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    /// Separate entitlement for `pty.input` RCE surface (Opus P0-7); off by default.
    #[serde(default)]
    pub pty_input_entitled: bool,
    /// Explicit E2EE crypto-audit gate opt-in (`X-Waylode-Crypto-Preview: ack`).
    /// Fail-closed `false` by default for sealed customer Space payloads, and
    /// the explicit local override for encrypted secret-bundle audit/testing
    /// harnesses while `[T-11]` is still open.
    #[serde(default)]
    pub allow_unreviewed_crypto: bool,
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
            signed_in: false,
            relay_url: None,
            pty_input_entitled: false,
            allow_unreviewed_crypto: false,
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
        let mut value: serde_json::Value = serde_json::from_slice(&buf)
            .map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
        if let Some(raw_bundle) = value.get("org_policy_bundle").cloned() {
            if raw_bundle.is_object()
                && (raw_bundle.get("execution_policy").is_some()
                    || raw_bundle.get("relay_policy").is_some())
            {
                let extracted = raw_bundle
                    .get("relay_policy")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                if let Some(obj) = value.as_object_mut() {
                    obj.insert("org_policy_bundle".to_string(), extracted);
                }
            }
        }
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

    /// Atomically persists `remote-control.json` to `config_dir` using a
    /// private `0600` temp file opened with `create_new` + `O_NOFOLLOW`,
    /// fsynced, and atomically renamed into place.
    pub fn save_to_dir(&self, config_dir: &Path) -> Result<PathBuf, String> {
        crate::fs_entry::ensure_private_dir(config_dir)?;
        let mut normalized = self.clone();
        normalized.version = REMOTE_CONFIG_SCHEMA_VERSION;
        let bytes = serde_json::to_vec_pretty(&normalized)
            .map_err(|e| format!("serialize remote config: {e}"))?;
        if bytes.len() as u64 > MAX_REMOTE_CONFIG_BYTES {
            return Err(format!(
                "remote config exceeds {} byte cap",
                MAX_REMOTE_CONFIG_BYTES
            ));
        }
        static SAVE_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SAVE_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let target = config_dir.join(REMOTE_CONFIG_FILE);
        let tmp = config_dir.join(format!(
            "{REMOTE_CONFIG_FILE}.tmp.{}.{seq}",
            std::process::id()
        ));
        match std::fs::remove_file(&tmp) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("clear {}: {e}", tmp.display())),
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let write = options.open(&tmp).and_then(|mut file| {
            use std::io::Write;
            file.write_all(&bytes)?;
            file.sync_all()
        });
        if let Err(e) = write {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("write {}: {e}", tmp.display()));
        }
        std::fs::rename(&tmp, &target).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("rename to {}: {e}", target.display())
        })?;
        Ok(target)
    }
}

/// Validated, ready-to-run relay settings produced only after all tier, opt-in,
/// URL, and Enterprise bundle checks succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveRelayConfig {
    pub tier: Tier,
    pub signed_in: bool,
    pub relay_url: String,
    pub remote_approval_policy: RemoteApprovalPolicy,
    pub pty_input_entitled: bool,
    pub allow_unreviewed_crypto: bool,
    pub keychain_access_group: String,
    pub org_id: Option<String>,
    pub allowed_siem_sinks: Vec<SiemSinkDescriptor>,
    pub workspace_roots: Vec<PathBuf>,
}

impl EffectiveRelayConfig {
    pub fn allows_capability(&self, cap: RelayCapability) -> bool {
        if !self.tier.allows_capability(cap) {
            return false;
        }
        if self.tier == Tier::Free && !self.signed_in {
            return false;
        }
        if cap.requires_crypto_audit_gate() && !self.allow_unreviewed_crypto {
            return false;
        }
        true
    }
}

/// Why `wayloded --relay` or a capability gate refused to start.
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
/// `tier == Free && !signed_in` or `!remote_control_enabled`.
///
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

/// Validates an edition-boundary capability gate before opening any socket or Keychain anchor.
///
/// All five Enterprise capabilities (`org_signed_policy_bundles`, `siem_soc2_audit_export`,
/// `oidc_scim`, `byoc_relay`, `mdm`) fail closed on non-Enterprise tiers before any I/O.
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
    let mut allowed_siem_sinks = Vec::new();
    let mut relay_url = cfg
        .relay_url
        .clone()
        .filter(|u| !u.trim().is_empty())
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
            allowed_siem_sinks = bundle.allowed_siem_sinks.clone();
            if let Some(bundle_url) = &bundle.relay_url {
                if !bundle_url.trim().is_empty() {
                    relay_url = bundle_url.clone();
                }
            }
        } else if cfg
            .relay_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty() && !is_default_cloud_relay_url(u))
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
    {
        let loopback_override_allowed = cfg.allow_insecure_loopback
            && url::Url::parse(&relay_url)
                .ok()
                .is_some_and(|parsed| is_loopback_host(parsed.host_str()));
        if !loopback_override_allowed {
            return Err(RelayGateError::InvalidRelayUrl(format!(
                "custom BYOC relay_url is only permitted on enterprise tier (got tier '{}')",
                cfg.tier.as_str()
            )));
        }
    }

    validate_relay_url(&relay_url, cfg.allow_insecure_loopback)?;

    Ok(EffectiveRelayConfig {
        tier: cfg.tier,
        signed_in: cfg.signed_in,
        relay_url,
        remote_approval_policy,
        pty_input_entitled,
        allow_unreviewed_crypto: cfg.allow_unreviewed_crypto,
        keychain_access_group: cfg.keychain_access_group.clone(),
        org_id,
        allowed_siem_sinks,
        workspace_roots: cfg.workspace_roots.clone(),
    })
}

fn is_loopback_host(host: Option<&str>) -> bool {
    matches!(host, Some("127.0.0.1" | "localhost" | "[::1]" | "::1"))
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
            if !is_loopback_host(parsed.host_str()) {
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
    use crate::macos_cf::{CFTypeRef, OwnedCf};
    use std::ffi::c_void;

    type SecKeychainRef = *mut c_void;
    type OSStatus = i32;

    const K_SEC_UNLOCK_STATE_STATUS: u32 = 1;
    const K_SEC_READ_PERM_STATUS: u32 = 2;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecKeychainCopyDefault(keychain: *mut SecKeychainRef) -> OSStatus;
        fn SecKeychainGetStatus(keychain: SecKeychainRef, keychain_status: *mut u32) -> OSStatus;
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
        let _kc_guard = OwnedCf::new(kc as CFTypeRef);
        let mut status: u32 = 0;
        // SAFETY: `kc` is a valid retained SecKeychainRef and `status` is an initialized out-pointer.
        let status_rc = unsafe { SecKeychainGetStatus(kc, &mut status) };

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

/// Non-blocking Keychain probe. Never triggers a GUI prompt or hangs.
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
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    {
        match crate::secitem::probe_os_keychain_status() {
            crate::secitem::KeychainProbeOutcome::Unlocked => KeychainStatus::Unlocked {
                access_group: access_group.to_string(),
            },
            crate::secitem::KeychainProbeOutcome::Locked(reason) => {
                KeychainStatus::KeychainLocked { reason }
            }
            crate::secitem::KeychainProbeOutcome::Unavailable(reason) => {
                KeychainStatus::Unavailable { reason }
            }
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = access_group;
        KeychainStatus::Unavailable {
            reason: "OS keychain trust anchor is not supported on this platform".into(),
        }
    }
}

#[cfg(test)]
mod edition_contract_tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn enterprise_capabilities_match_edition_boundary_schema_exactly() {
        let schema_raw = include_str!(
            "../../../specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json"
        );
        let schema: serde_json::Value =
            serde_json::from_str(schema_raw).expect("parse edition-boundary.schema.json");
        let wire_tiers = schema["examples"][0]["wire_tiers"]
            .as_array()
            .expect("wire_tiers example array");

        let enterprise_tier = wire_tiers
            .iter()
            .find(|t| t["tier_id"].as_str() == Some("enterprise"))
            .expect("enterprise tier in schema");
        let schema_enterprise_caps: BTreeSet<&str> = enterprise_tier["capabilities"]
            .as_array()
            .expect("enterprise capabilities array")
            .iter()
            .map(|v| v.as_str().expect("string capability"))
            .collect();

        let rust_enterprise_caps: BTreeSet<&str> = RelayCapability::ENTERPRISE
            .iter()
            .map(|cap| cap.as_str())
            .collect();

        assert_eq!(
            rust_enterprise_caps, schema_enterprise_caps,
            "RelayCapability::ENTERPRISE must match edition-boundary.schema.json enterprise capabilities"
        );
        assert_eq!(rust_enterprise_caps.len(), 5);

        // Verify every Enterprise capability fails closed on Free/Pro/Team and passes on Enterprise.
        let now = 1_750_000_000i64;
        for &cap in RelayCapability::ENTERPRISE {
            assert_eq!(cap.minimum_tier(), Tier::Enterprise);
            for non_ent in [Tier::Free, Tier::Pro, Tier::Team] {
                assert!(!non_ent.allows_capability(cap));
                let cfg = RemoteControlConfig {
                    tier: non_ent,
                    remote_control_enabled: true,
                    ..Default::default()
                };
                let err = evaluate_capability_gate(&cfg, cap, None, now)
                    .expect_err("non-enterprise tier must fail closed");
                assert_eq!(err.exit_code(), EXIT_CODE_FREE_OR_DISABLED);
            }
            assert!(Tier::Enterprise.allows_capability(cap));
            let ent_cfg = RemoteControlConfig {
                tier: Tier::Enterprise,
                remote_control_enabled: true,
                ..Default::default()
            };
            assert!(evaluate_capability_gate(&ent_cfg, cap, None, now).is_ok());
        }
    }

    #[test]
    fn org_policy_bundle_signs_and_verifies_siem_sinks_and_rejects_tampering_or_plaintext() {
        let sk = SigningKey::from_bytes(&[0x42u8; 32]);
        let vk = sk.verifying_key();
        let now = 1_750_000_000i64;

        let sinks = vec![
            SiemSinkDescriptor {
                id: "splunk-hec".into(),
                kind: SiemSinkKind::Webhook,
                endpoint: "https://siem.corp.example/services/collector".into(),
                tls_cert_pin_sha256: Some("a".repeat(64)),
            },
            SiemSinkDescriptor {
                id: "syslog-main".into(),
                kind: SiemSinkKind::SyslogTls,
                endpoint: "tls://syslog.corp.example:6514".into(),
                tls_cert_pin_sha256: None,
            },
            SiemSinkDescriptor {
                id: "soc2-s3".into(),
                kind: SiemSinkKind::S3,
                endpoint: "https://s3.us-east-1.amazonaws.com/corp-audit".into(),
                tls_cert_pin_sha256: None,
            },
        ];

        let bundle = OrgPolicyBundle::sign_with_siem_sinks(
            &sk,
            "acme-corp",
            None,
            RemoteApprovalPolicy::StepUp,
            false,
            now - 60,
            now + 3600,
            "org-key-1",
            sinks,
        );
        bundle.verify(&vk, now).expect("valid signed bundle");
        assert!(bundle
            .find_allowed_siem_sink(
                SiemSinkKind::Webhook,
                "https://siem.corp.example/services/collector/"
            )
            .is_some());
        assert!(bundle
            .find_allowed_siem_sink(SiemSinkKind::Webhook, "https://evil.example/collect")
            .is_none());

        // Tampering with an endpoint breaks Ed25519 verification.
        let mut tampered = bundle.clone();
        tampered.allowed_siem_sinks[0].endpoint = "https://evil.example/collect".into();
        assert!(tampered.verify(&vk, now).is_err());

        // Plaintext HTTP webhook is rejected even if signed.
        let plaintext_bundle = OrgPolicyBundle::sign_with_siem_sinks(
            &sk,
            "acme-corp",
            None,
            RemoteApprovalPolicy::StepUp,
            false,
            now - 60,
            now + 3600,
            "org-key-1",
            vec![SiemSinkDescriptor {
                id: "bad-http".into(),
                kind: SiemSinkKind::Webhook,
                endpoint: "http://siem.corp.example/collect".into(),
                tls_cert_pin_sha256: None,
            }],
        );
        assert!(plaintext_bundle
            .verify(&vk, now)
            .unwrap_err()
            .contains("refuses non-HTTPS"));
    }
}
