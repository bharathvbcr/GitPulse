//! Public Waylode Primary & Waylode Labs edition boundary contract.
//!
//! Owns the canonical wire-tier definitions ([`Tier`]), hosted capability
//! catalog ([`RelayCapability`]), offline Ed25519-signed Enterprise policy
//! bundles ([`OrgPolicyBundle`]), Primary offline detection
//! ([`is_primary_offline`]), and capability gate evaluation
//! ([`evaluate_capability_gate`]).
//!
//! This crate is licensed `MIT OR Apache-2.0` and intentionally contains zero
//! private Labs billing logic, Stripe keys, or private relay endpoints.

use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Exit code emitted by `wayloded --relay` when tier is `free` or remote
/// control opt-in is disabled, or when the E2EE crypto-audit gate is active.
/// Guaranteed before opening any socket/network.
pub const EXIT_CODE_FREE_OR_DISABLED: i32 = 4;

/// Domain separation prefix for [`OrgPolicyBundle`] Ed25519 signatures.
pub const ORG_BUNDLE_DOMAIN: &[u8] = b"gitpulse-enterprise-policy/v1\0";
/// Allowed clock skew (seconds) when validating `OrgPolicyBundle::issued_at`.
pub const CLOCK_SKEW_SECS: i64 = 300;
/// Maximum allowed TTL (365 days in seconds) for an offline Enterprise bundle.
pub const MAX_ORG_BUNDLE_TTL_SECS: i64 = 365 * 24 * 3600;

/// Wire tier identifiers matching `edition-boundary.schema.json` and
/// `gitpulse-relay`'s `internal/entitlements`, ordered lowest to highest.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    #[default]
    Free,
    Pro,
    Team,
    Enterprise,
}

impl Tier {
    /// All four canonical wire tiers in ascending order.
    pub const ALL: &'static [Tier] = &[Tier::Free, Tier::Pro, Tier::Team, Tier::Enterprise];

    /// Wire identifier (`free`, `pro`, `team`, `enterprise`).
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Pro => "pro",
            Self::Team => "team",
            Self::Enterprise => "enterprise",
        }
    }

    /// Alias for [`Self::wire`].
    pub const fn as_str(self) -> &'static str {
        self.wire()
    }

    /// Parses a stored wire tier. Trims and ignores ASCII case; unknown values
    /// return `None` (fail closed).
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "free" => Some(Self::Free),
            "pro" => Some(Self::Pro),
            "team" => Some(Self::Team),
            "enterprise" => Some(Self::Enterprise),
            _ => None,
        }
    }

    /// Short user-facing display label matching `tierLabel` in the desktop UI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Pro => "Labs Geek",
            Self::Team => "Labs Geek Squad",
            Self::Enterprise => "Enterprise",
        }
    }

    /// Schema display name in `edition-boundary.schema.json`.
    pub const fn schema_display_name(self) -> &'static str {
        match self {
            Self::Free => "Waylode Primary / Free Inbox",
            Self::Pro => "Labs Geek",
            Self::Team => "Labs Geek Squad",
            Self::Enterprise => "Enterprise",
        }
    }

    /// Edition string (`"primary"` or `"labs"`) matching `edition-boundary.schema.json`.
    pub const fn edition(self) -> &'static str {
        match self {
            Self::Free => "primary",
            Self::Pro | Self::Team | Self::Enterprise => "labs",
        }
    }

    pub const fn is_paywalled(self) -> bool {
        !matches!(self, Self::Free)
    }

    pub const fn allows_remote_control(self) -> bool {
        matches!(self, Self::Pro | Self::Team | Self::Enterprise)
    }

    pub const fn allows_space_labs(self) -> bool {
        matches!(self, Self::Team | Self::Enterprise)
    }

    pub fn allows_capability(self, cap: RelayCapability) -> bool {
        self >= cap.minimum_tier()
    }
}

/// Explicit capability gates covering all 15 capabilities in
/// `edition-boundary.schema.json` plus the 3 reconciled Space capabilities
/// (`team_presence`, `team_blast`, `cloud_a2a`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayCapability {
    // Free (Primary / Free Inbox)
    ShareReceivingInbox,
    // Pro (Labs Geek)
    DeviceSync,
    #[serde(rename = "task_sharing_5")]
    TaskSharing,
    R2DevmapCache,
    MobileSteering,
    PrivatePrGates,
    // Team (Labs Geek Squad)
    SpaceRadar,
    TeamKillswitch,
    UnlimitedPrivatePrGates,
    TeamSpendRollups,
    // Reconciled Team Space capabilities (E2EE-gated)
    TeamPresence,
    TeamBlast,
    CloudA2a,
    // Enterprise
    OrgSignedPolicyBundles,
    SiemSoc2AuditExport,
    OidcScim,
    ByocRelay,
    Mdm,
}

impl RelayCapability {
    /// Complete list of all 18 capabilities (15 schema capabilities + 3 reconciled Space capabilities).
    pub const ALL: &'static [RelayCapability] = &[
        Self::ShareReceivingInbox,
        Self::DeviceSync,
        Self::TaskSharing,
        Self::R2DevmapCache,
        Self::MobileSteering,
        Self::PrivatePrGates,
        Self::SpaceRadar,
        Self::TeamKillswitch,
        Self::UnlimitedPrivatePrGates,
        Self::TeamSpendRollups,
        Self::TeamPresence,
        Self::TeamBlast,
        Self::CloudA2a,
        Self::OrgSignedPolicyBundles,
        Self::SiemSoc2AuditExport,
        Self::OidcScim,
        Self::ByocRelay,
        Self::Mdm,
    ];

    /// Reconciled Space capabilities enforced at `Tier::Team` beyond the 15-entry schema example.
    pub const RECONCILED_SPACE_CAPABILITIES: &'static [RelayCapability] =
        &[Self::TeamPresence, Self::TeamBlast, Self::CloudA2a];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ShareReceivingInbox => "share_receiving_inbox",
            Self::DeviceSync => "device_sync",
            Self::TaskSharing => "task_sharing_5",
            Self::R2DevmapCache => "r2_devmap_cache",
            Self::MobileSteering => "mobile_steering",
            Self::PrivatePrGates => "private_pr_gates",
            Self::SpaceRadar => "space_radar",
            Self::TeamKillswitch => "team_killswitch",
            Self::UnlimitedPrivatePrGates => "unlimited_private_pr_gates",
            Self::TeamSpendRollups => "team_spend_rollups",
            Self::TeamPresence => "team_presence",
            Self::TeamBlast => "team_blast",
            Self::CloudA2a => "cloud_a2a",
            Self::OrgSignedPolicyBundles => "org_signed_policy_bundles",
            Self::SiemSoc2AuditExport => "siem_soc2_audit_export",
            Self::OidcScim => "oidc_scim",
            Self::ByocRelay => "byoc_relay",
            Self::Mdm => "mdm",
        }
    }

    pub fn from_str_id(raw: &str) -> Option<Self> {
        let normalized = raw.trim();
        Self::ALL.iter().copied().find(|c| c.as_str() == normalized)
    }

    pub const fn is_reconciled_space_capability(self) -> bool {
        matches!(self, Self::TeamPresence | Self::TeamBlast | Self::CloudA2a)
    }

    /// Whether this capability carries sealed customer payloads and must remain
    /// fail-closed until the external E2EE cryptographic audit is complete.
    pub const fn requires_crypto_audit_gate(self) -> bool {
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

    pub const fn minimum_tier(self) -> Tier {
        match self {
            Self::ShareReceivingInbox => Tier::Free,
            Self::DeviceSync
            | Self::TaskSharing
            | Self::R2DevmapCache
            | Self::MobileSteering
            | Self::PrivatePrGates => Tier::Pro,
            Self::SpaceRadar
            | Self::TeamKillswitch
            | Self::UnlimitedPrivatePrGates
            | Self::TeamSpendRollups
            | Self::TeamPresence
            | Self::TeamBlast
            | Self::CloudA2a => Tier::Team,
            Self::OrgSignedPolicyBundles
            | Self::SiemSoc2AuditExport
            | Self::OidcScim
            | Self::ByocRelay
            | Self::Mdm => Tier::Enterprise,
        }
    }

    pub const fn edition(self) -> &'static str {
        self.minimum_tier().edition()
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

/// Endpoint-free input to [`is_primary_offline`], [`evaluate_crypto_audit_gate`],
/// and [`evaluate_capability_gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CapabilityGateInput<'a> {
    pub tier: Tier,
    pub signed_in: bool,
    pub remote_control_enabled: bool,
    pub allow_unreviewed_crypto: bool,
    pub testing_while_billing_pending: bool,
    pub pty_input_entitled: bool,
    pub org_policy_bundle: Option<&'a OrgPolicyBundle>,
}

/// Validated edition/tier/bundle gate outcome returned by [`evaluate_capability_gate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityGateDecision {
    pub tier: Tier,
    pub remote_approval_policy: RemoteApprovalPolicy,
    pub pty_input_entitled: bool,
    pub org_id: Option<String>,
    pub relay_url_override: Option<String>,
}

/// Why an edition-boundary capability gate refused an operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditionGateError {
    /// Hard Free/Local invariant: exit code `4`, zero sockets/network opened.
    FreeOrDisabled(String),
    /// E2EE audit gate active (`allow_unreviewed_crypto == false`); fail-closed.
    CryptoAuditGateActive(String),
    /// Enterprise policy bundle missing signature / expired / invalid.
    InvalidEnterpriseBundle(String),
}

impl EditionGateError {
    pub const fn exit_code(&self) -> i32 {
        match self {
            Self::FreeOrDisabled(_) | Self::CryptoAuditGateActive(_) => EXIT_CODE_FREE_OR_DISABLED,
            Self::InvalidEnterpriseBundle(_) => 1,
        }
    }
}

impl std::fmt::Display for EditionGateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FreeOrDisabled(msg)
            | Self::CryptoAuditGateActive(msg)
            | Self::InvalidEnterpriseBundle(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for EditionGateError {}

/// Returns `true` when the profile is in Waylode Primary offline mode:
/// `tier == Free && !signed_in` (unless in testing paywall mode) or `!remote_control_enabled`.
///
/// Callers MUST check this before opening any socket, making any HTTP request,
/// spawning background relay tasks, or prompting the OS Keychain.
pub const fn is_primary_offline(input: &CapabilityGateInput<'_>) -> bool {
    let free_offline = matches!(input.tier, Tier::Free)
        && !input.signed_in
        && !input.testing_while_billing_pending;
    free_offline || !input.remote_control_enabled
}

/// Enforces the E2EE crypto-audit gate fail-closed for sealed customer payloads.
pub fn evaluate_crypto_audit_gate(input: &CapabilityGateInput<'_>) -> Result<(), EditionGateError> {
    if !input.allow_unreviewed_crypto {
        return Err(EditionGateError::CryptoAuditGateActive(
            "E2EE crypto audit gate is active: set allow_unreviewed_crypto=true to send X-Waylode-Crypto-Preview: ack for sealed Space payloads"
                .into(),
        ));
    }
    Ok(())
}

/// Validates an edition-boundary capability gate before opening any socket or Keychain anchor.
///
/// Enterprise-tier capabilities are never waived even when
/// `testing_while_billing_pending` is `true`. When `tier == Tier::Enterprise`
/// and an [`OrgPolicyBundle`] is attached, its Ed25519 signature and validity
/// window are verified against `pinned_org_key` at `now_secs`.
pub fn evaluate_capability_gate(
    input: &CapabilityGateInput<'_>,
    capability: RelayCapability,
    pinned_org_key: Option<&VerifyingKey>,
    now_secs: i64,
) -> Result<CapabilityGateDecision, EditionGateError> {
    if is_primary_offline(input) {
        return Err(EditionGateError::FreeOrDisabled(
            "Waylode Primary offline mode active: zero network calls, zero sockets, zero Keychain prompts"
                .into(),
        ));
    }

    let waived_for_testing =
        input.testing_while_billing_pending && capability.minimum_tier() < Tier::Enterprise;
    if !waived_for_testing && !input.tier.allows_capability(capability) {
        return Err(EditionGateError::FreeOrDisabled(format!(
            "capability '{}' requires tier '{}' or higher (current tier: '{}')",
            capability.as_str(),
            capability.minimum_tier().as_str(),
            input.tier.as_str()
        )));
    }

    if capability.requires_crypto_audit_gate() {
        evaluate_crypto_audit_gate(input)?;
    }

    let mut remote_approval_policy = RemoteApprovalPolicy::Allow;
    let mut pty_input_entitled = input.pty_input_entitled;
    let mut org_id = None;
    let mut relay_url_override = None;

    if input.tier == Tier::Enterprise {
        if let Some(bundle) = input.org_policy_bundle {
            let org_key = pinned_org_key.ok_or_else(|| {
                EditionGateError::InvalidEnterpriseBundle(
                    "enterprise policy bundle present but no pinned org verifying key was supplied"
                        .into(),
                )
            })?;
            bundle
                .verify(org_key, now_secs)
                .map_err(EditionGateError::InvalidEnterpriseBundle)?;
            remote_approval_policy = bundle.remote_approval;
            // Org bundle can only narrow, never unilaterally enable pty_input
            // without explicit local entitlement too.
            pty_input_entitled = input.pty_input_entitled && bundle.allow_pty_input;
            org_id = Some(bundle.org_id.clone());
            relay_url_override = bundle
                .relay_url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(str::to_string);
        }
    }

    Ok(CapabilityGateDecision {
        tier: input.tier,
        remote_approval_policy,
        pty_input_entitled,
        org_id,
        relay_url_override,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    const EMBEDDED_SCHEMA_JSON: &str = include_str!("../contracts/edition-boundary.schema.json");

    #[test]
    fn embedded_schema_matches_tiers_and_capabilities_exactly() {
        let schema: serde_json::Value =
            serde_json::from_str(EMBEDDED_SCHEMA_JSON).expect("schema JSON must parse");

        // Verify schema enum lists match Tier::ALL.
        let tier_enum: Vec<&str> = schema["properties"]["wire_tiers"]["items"]["properties"]
            ["tier_id"]["enum"]
            .as_array()
            .expect("wire_tiers tier_id enum")
            .iter()
            .map(|v| v.as_str().expect("string"))
            .collect();
        let rust_tiers: Vec<&str> = Tier::ALL.iter().map(|t| t.as_str()).collect();
        assert_eq!(tier_enum, rust_tiers);

        // Verify examples[0].wire_tiers against Rust Tier + RelayCapability tables.
        let example = &schema["examples"][0];
        let wire_tiers = example["wire_tiers"]
            .as_array()
            .expect("examples[0].wire_tiers array");
        assert_eq!(wire_tiers.len(), Tier::ALL.len());

        let mut schema_caps: BTreeMap<String, (String, String)> = BTreeMap::new();
        for wt in wire_tiers {
            let tier_id = wt["tier_id"].as_str().expect("tier_id");
            let display_name = wt["display_name"].as_str().expect("display_name");
            let edition = wt["edition"].as_str().expect("edition");
            let paywalled = wt["paywalled"].as_bool().expect("paywalled");

            let tier = Tier::from_wire(tier_id)
                .unwrap_or_else(|| panic!("schema tier_id '{tier_id}' missing in Rust Tier"));
            assert_eq!(tier.schema_display_name(), display_name);
            assert_eq!(tier.edition(), edition);
            assert_eq!(tier.is_paywalled(), paywalled);

            let caps = wt["capabilities"].as_array().expect("capabilities array");
            for cap_val in caps {
                let cap_str = cap_val.as_str().expect("capability string");
                let cap = RelayCapability::from_str_id(cap_str).unwrap_or_else(|| {
                    panic!(
                        "schema capability '{cap_str}' (tier '{tier_id}') missing in Rust RelayCapability"
                    )
                });
                assert_eq!(
                    cap.minimum_tier(),
                    tier,
                    "minimum_tier mismatch for capability '{cap_str}'"
                );
                assert_eq!(
                    cap.edition(),
                    edition,
                    "edition mismatch for capability '{cap_str}'"
                );
                assert!(
                    schema_caps
                        .insert(
                            cap_str.to_string(),
                            (tier_id.to_string(), edition.to_string())
                        )
                        .is_none(),
                    "duplicate capability '{cap_str}' in schema"
                );
            }
        }

        // Exactly 15 canonical capabilities in the schema example.
        assert_eq!(schema_caps.len(), 15);

        // Every Rust RelayCapability must appear either in the schema or in RECONCILED_SPACE_CAPABILITIES.
        let reconciled: BTreeSet<&str> = RelayCapability::RECONCILED_SPACE_CAPABILITIES
            .iter()
            .map(|c| c.as_str())
            .collect();
        assert_eq!(
            reconciled,
            BTreeSet::from(["team_presence", "team_blast", "cloud_a2a"])
        );

        let mut seen_rust_names = BTreeSet::new();
        for &cap in RelayCapability::ALL {
            assert!(
                seen_rust_names.insert(cap.as_str()),
                "duplicate RelayCapability::as_str '{}'",
                cap.as_str()
            );
            if !schema_caps.contains_key(cap.as_str()) {
                assert!(
                    cap.is_reconciled_space_capability() && reconciled.contains(cap.as_str()),
                    "Rust capability '{}' is neither in edition-boundary.schema.json nor in RECONCILED_SPACE_CAPABILITIES",
                    cap.as_str()
                );
                assert_eq!(cap.minimum_tier(), Tier::Team);
                assert_eq!(cap.edition(), "labs");
            }
        }
    }

    #[test]
    fn enforces_all_five_previously_ungated_capabilities() {
        let team_caps = [
            RelayCapability::UnlimitedPrivatePrGates,
            RelayCapability::TeamSpendRollups,
        ];
        let enterprise_caps = [
            RelayCapability::SiemSoc2AuditExport,
            RelayCapability::OidcScim,
            RelayCapability::Mdm,
        ];

        // Default Primary offline refuses everything with exit code 4.
        let offline = CapabilityGateInput::default();
        assert!(is_primary_offline(&offline));
        for cap in team_caps.into_iter().chain(enterprise_caps) {
            let err = evaluate_capability_gate(&offline, cap, None, 0).unwrap_err();
            assert_eq!(err.exit_code(), EXIT_CODE_FREE_OR_DISABLED);
        }

        // Pro is refused for both Team and Enterprise capabilities.
        let pro = CapabilityGateInput {
            tier: Tier::Pro,
            signed_in: true,
            remote_control_enabled: true,
            allow_unreviewed_crypto: true,
            testing_while_billing_pending: false,
            pty_input_entitled: false,
            org_policy_bundle: None,
        };
        for cap in team_caps.into_iter().chain(enterprise_caps) {
            assert!(matches!(
                evaluate_capability_gate(&pro, cap, None, 0),
                Err(EditionGateError::FreeOrDisabled(_))
            ));
        }

        // Team allows Team capabilities, refuses Enterprise capabilities.
        let team = CapabilityGateInput {
            tier: Tier::Team,
            ..pro
        };
        for cap in team_caps {
            assert!(evaluate_capability_gate(&team, cap, None, 0).is_ok());
        }
        for cap in enterprise_caps {
            assert!(matches!(
                evaluate_capability_gate(&team, cap, None, 0),
                Err(EditionGateError::FreeOrDisabled(_))
            ));
        }

        // Testing mode waives Team capabilities, NEVER Enterprise capabilities.
        let free_testing = CapabilityGateInput {
            tier: Tier::Free,
            signed_in: true,
            remote_control_enabled: true,
            allow_unreviewed_crypto: true,
            testing_while_billing_pending: true,
            pty_input_entitled: false,
            org_policy_bundle: None,
        };
        for cap in team_caps {
            assert!(evaluate_capability_gate(&free_testing, cap, None, 0).is_ok());
        }
        for cap in enterprise_caps {
            assert!(matches!(
                evaluate_capability_gate(&free_testing, cap, None, 0),
                Err(EditionGateError::FreeOrDisabled(_))
            ));
        }

        // Enterprise allows all 5.
        let enterprise = CapabilityGateInput {
            tier: Tier::Enterprise,
            ..pro
        };
        for cap in team_caps.into_iter().chain(enterprise_caps) {
            assert!(evaluate_capability_gate(&enterprise, cap, None, 0).is_ok());
        }
    }

    #[test]
    fn crypto_audit_gate_fails_closed_for_e2ee_capabilities() {
        let team_no_ack = CapabilityGateInput {
            tier: Tier::Team,
            signed_in: true,
            remote_control_enabled: true,
            allow_unreviewed_crypto: false,
            testing_while_billing_pending: false,
            pty_input_entitled: false,
            org_policy_bundle: None,
        };
        for cap in [
            RelayCapability::DeviceSync,
            RelayCapability::SpaceRadar,
            RelayCapability::TeamPresence,
            RelayCapability::TeamBlast,
            RelayCapability::CloudA2a,
            RelayCapability::TeamKillswitch,
        ] {
            let err = evaluate_capability_gate(&team_no_ack, cap, None, 0).unwrap_err();
            assert!(matches!(err, EditionGateError::CryptoAuditGateActive(_)));
            assert_eq!(err.exit_code(), EXIT_CODE_FREE_OR_DISABLED);
        }
    }

    #[test]
    fn org_policy_bundle_signs_and_verifies_strictly() {
        let signing_key = SigningKey::from_bytes(&[0x42u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let now = 1_750_000_000i64;
        let bundle = OrgPolicyBundle::sign(
            &signing_key,
            "acme-corp",
            Some("wss://relay.acme.internal".into()),
            RemoteApprovalPolicy::StepUp,
            false,
            now - 60,
            now + 86_400,
            "org-key-1",
        );
        assert!(bundle.verify(&verifying_key, now).is_ok());
        assert!(bundle.verify(&verifying_key, now + 86_401).is_err());

        let ent_input = CapabilityGateInput {
            tier: Tier::Enterprise,
            signed_in: true,
            remote_control_enabled: true,
            allow_unreviewed_crypto: true,
            testing_while_billing_pending: false,
            pty_input_entitled: true,
            org_policy_bundle: Some(&bundle),
        };
        let decision =
            evaluate_capability_gate(&ent_input, RelayCapability::Mdm, Some(&verifying_key), now)
                .expect("valid enterprise bundle must pass");
        assert_eq!(decision.org_id.as_deref(), Some("acme-corp"));
        assert_eq!(
            decision.remote_approval_policy,
            RemoteApprovalPolicy::StepUp
        );
        assert!(!decision.pty_input_entitled);
        assert_eq!(
            decision.relay_url_override.as_deref(),
            Some("wss://relay.acme.internal")
        );

        let err =
            evaluate_capability_gate(&ent_input, RelayCapability::Mdm, None, now).unwrap_err();
        assert!(matches!(err, EditionGateError::InvalidEnterpriseBundle(_)));
        assert_eq!(err.exit_code(), 1);

        let mut tampered = bundle.clone();
        tampered.allow_pty_input = true;
        assert!(tampered.verify(&verifying_key, now).is_err());
    }
}
