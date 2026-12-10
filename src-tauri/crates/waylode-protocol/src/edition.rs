//! Shared Waylode Primary / Waylode Labs edition boundary and E2EE
//! crypto-audit gate rules.
//!
//! This module is intentionally pure and mobile-safe: zero filesystem I/O,
//! zero billing/paywall provider logic, and zero desktop/Tauri dependencies so
//! both Waylode Primary (`GitPulse`), Waylode Labs (`GitPulse-labs`), and
//! UniFFI mobile targets compile against one source of truth.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Exit code emitted by `wayloded --relay` when tier is `free`, remote control
/// opt-in is disabled, or an E2EE crypto-audit gate blocks execution.
/// Guaranteed before opening any socket or network connection.
pub const EXIT_CODE_FREE_OR_DISABLED: i32 = 4;

/// Default cloud relay WebSocket URL for `pro` and `team` tiers.
pub const DEFAULT_CLOUD_RELAY_URL: &str = "wss://relay.waylode.dev";

/// Legacy GitPulse cloud relay WebSocket URL accepted for backwards compatibility.
pub const LEGACY_CLOUD_RELAY_URL: &str = "wss://relay.gitpulse.dev";

/// Default macOS Data Protection Keychain Access Group shared between
/// Waylode Desktop and `wayloded --relay` in notarized builds.
pub const DEFAULT_KEYCHAIN_ACCESS_GROUP: &str = "dev.vbcr.waylode.shared";

/// Legacy GitPulse macOS Keychain Access Group checked as read fallback.
pub const LEGACY_KEYCHAIN_ACCESS_GROUP: &str = "com.gitpulse.desktop.shared";

/// Compile-time constant until external cryptography audit signs off.
///
/// Must remain `false` until the external E2EE cryptographic review is
/// completed and recorded.
pub const CRYPTO_AUDIT_APPROVED: bool = false;

/// HTTP/WS header sent when a user has explicitly acknowledged the E2EE
/// cryptography preview gate.
pub const PREVIEW_ACK_HEADER: &str = "X-Waylode-Crypto-Preview";

/// Expected value of [`PREVIEW_ACK_HEADER`] when preview acknowledgement is active.
pub const PREVIEW_ACK_VALUE: &str = "ack";

/// CLI flag enabling unreviewed E2EE preview payloads on `wayloded --relay`.
pub const RELAY_FLAG_ALLOW_UNREVIEWED_CRYPTO: &str = "--allow-unreviewed-crypto";

/// Machine-readable relay error code returned when the E2EE crypto-audit gate blocks a request.
pub const RELAY_ERROR_CRYPTO_AUDIT_GATE_ACTIVE: &str = "crypto_audit_gate_active";

/// Returns `true` if `raw` matches either [`DEFAULT_CLOUD_RELAY_URL`] or
/// [`LEGACY_CLOUD_RELAY_URL`] after trimming whitespace and trailing slashes.
pub fn is_default_cloud_relay_url(raw: &str) -> bool {
    let trimmed = raw.trim().trim_end_matches('/');
    trimmed == DEFAULT_CLOUD_RELAY_URL || trimmed == LEGACY_CLOUD_RELAY_URL
}

/// Wire tier identifiers matching `gitpulse-relay`'s `internal/entitlements`
/// and `edition-boundary.schema.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    /// Waylode Primary / Free Inbox tier.
    #[default]
    Free,
    /// Labs Geek personal subscription tier.
    Pro,
    /// Labs Geek Squad team/Space subscription tier.
    Team,
    /// Enterprise organization tier with signed policy bundles and BYOC relay.
    Enterprise,
}

impl Tier {
    /// Canonical wire string identifier for this tier.
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Free => "free",
            Tier::Pro => "pro",
            Tier::Team => "team",
            Tier::Enterprise => "enterprise",
        }
    }

    /// Edition classification (`"primary"` or `"labs"`) matching
    /// `edition-boundary.schema.json`.
    pub fn edition(self) -> &'static str {
        match self {
            Tier::Free => "primary",
            Tier::Pro | Tier::Team | Tier::Enterprise => "labs",
        }
    }

    /// Returns `true` when this tier permits remote control relay hosting.
    pub fn allows_remote_control(self) -> bool {
        matches!(self, Tier::Pro | Tier::Team | Tier::Enterprise)
    }

    /// Returns `true` when this tier permits multi-user Space Labs capabilities.
    pub fn allows_space_labs(self) -> bool {
        matches!(self, Tier::Team | Tier::Enterprise)
    }

    /// Returns `true` when this tier satisfies the minimum tier for `cap`.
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
            | RelayCapability::TeamKillswitch => matches!(self, Tier::Team | Tier::Enterprise),
            RelayCapability::OrgSignedPolicyBundles | RelayCapability::ByocRelay => {
                matches!(self, Tier::Enterprise)
            }
        }
    }
}

/// Explicit host-side relay capability gates matching
/// `specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayCapability {
    /// Signed-in free share-receiving inbox.
    ShareReceivingInbox,
    /// Encrypted cross-device state synchronization.
    DeviceSync,
    /// Task sharing up to 5 recipients (`task_sharing_5`).
    #[serde(rename = "task_sharing_5")]
    TaskSharing,
    /// Hosted R2 DevMap index cache.
    R2DevmapCache,
    /// Mobile remote steering and approvals.
    MobileSteering,
    /// Hosted private-repository DevCouncil PR gates.
    PrivatePrGates,
    /// Shared Space collision radar.
    SpaceRadar,
    /// Shared Space team presence heartbeats and overlap detection.
    TeamPresence,
    /// Shared Space blast radius notifications.
    TeamBlast,
    /// Cloud agent-to-agent (A2A) Space messaging.
    CloudA2a,
    /// Organization/Space signed killswitch control.
    TeamKillswitch,
    /// Offline Ed25519 org-signed Enterprise policy bundles.
    OrgSignedPolicyBundles,
    /// Enterprise bring-your-own-cloud (BYOC) relay routing.
    ByocRelay,
}

/// Complete ordered slice of every [`RelayCapability`] variant.
pub const ALL_CAPABILITIES: &[RelayCapability] = &[
    RelayCapability::ShareReceivingInbox,
    RelayCapability::DeviceSync,
    RelayCapability::TaskSharing,
    RelayCapability::R2DevmapCache,
    RelayCapability::MobileSteering,
    RelayCapability::PrivatePrGates,
    RelayCapability::SpaceRadar,
    RelayCapability::TeamPresence,
    RelayCapability::TeamBlast,
    RelayCapability::CloudA2a,
    RelayCapability::TeamKillswitch,
    RelayCapability::OrgSignedPolicyBundles,
    RelayCapability::ByocRelay,
];

/// Canonical slice of every [`RelayCapability`] that fails closed behind the
/// E2EE cryptography audit gate while [`CRYPTO_AUDIT_APPROVED`] is `false`.
pub const CRYPTO_GATED_CAPABILITIES: &[RelayCapability] = &[
    RelayCapability::DeviceSync,
    RelayCapability::SpaceRadar,
    RelayCapability::TeamPresence,
    RelayCapability::TeamBlast,
    RelayCapability::CloudA2a,
    RelayCapability::TeamKillswitch,
];

impl RelayCapability {
    /// Returns an iterator over every [`RelayCapability`] variant in canonical order.
    pub fn all() -> impl Iterator<Item = Self> {
        ALL_CAPABILITIES.iter().copied()
    }

    /// Canonical wire and feature ID string for this capability.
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
            Self::OrgSignedPolicyBundles => "org_signed_policy_bundles",
            Self::ByocRelay => "byoc_relay",
        }
    }

    /// Looks up a [`RelayCapability`] by its canonical wire/feature ID string.
    pub fn from_feature_id(id: &str) -> Option<Self> {
        Self::all().find(|cap| cap.as_str() == id)
    }

    /// Returns `true` when this capability requires the E2EE cryptography audit
    /// gate (`CRYPTO_AUDIT_APPROVED` or explicit preview acknowledgement).
    pub fn requires_crypto_audit_gate(self) -> bool {
        CRYPTO_GATED_CAPABILITIES.contains(&self)
    }

    /// Returns the lowest [`Tier`] that grants this capability.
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
            | Self::TeamKillswitch => Tier::Team,
            Self::OrgSignedPolicyBundles | Self::ByocRelay => Tier::Enterprise,
        }
    }
}

/// Why `wayloded --relay` or a Labs capability gate refused execution.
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
    /// Process exit code associated with this gate refusal.
    pub fn exit_code(&self) -> i32 {
        match self {
            RelayGateError::FreeOrDisabled(_) | RelayGateError::CryptoAuditGateActive(_) => {
                EXIT_CODE_FREE_OR_DISABLED
            }
            RelayGateError::InvalidEnterpriseBundle(_) | RelayGateError::InvalidRelayUrl(_) => 1,
        }
    }
}

impl fmt::Display for RelayGateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RelayGateError::FreeOrDisabled(msg)
            | RelayGateError::CryptoAuditGateActive(msg)
            | RelayGateError::InvalidEnterpriseBundle(msg)
            | RelayGateError::InvalidRelayUrl(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for RelayGateError {}

/// Pure, host-agnostic input for evaluating edition and crypto-audit gates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EditionGateInput {
    /// Active subscription or local wire tier.
    pub tier: Tier,
    /// Whether the user has explicitly signed in to a Waylode Labs account.
    pub signed_in: bool,
    /// Whether remote control / relay opt-in is enabled.
    pub remote_control_enabled: bool,
    /// Whether the user explicitly opted in to unreviewed E2EE preview payloads.
    pub allow_unreviewed_crypto: bool,
    /// Host-controlled testing bypass (e.g., Labs testing paywall mode).
    /// Always `false` in Waylode Primary.
    pub paywall_bypass: bool,
}

/// Returns `true` when the profile is in Waylode Primary offline mode:
/// `tier == Free && !signed_in` (unless `paywall_bypass` is active) or
/// `!remote_control_enabled`.
///
/// Callers MUST check this before opening any socket, making any HTTP request,
/// spawning background relay tasks, or prompting the OS Keychain.
pub fn is_primary_offline(input: &EditionGateInput) -> bool {
    let free_offline = input.tier == Tier::Free && !input.signed_in && !input.paywall_bypass;
    free_offline || !input.remote_control_enabled
}

/// Enforces the E2EE crypto-audit gate fail-closed for sealed customer payloads.
pub fn evaluate_crypto_audit_gate(allow_unreviewed_crypto: bool) -> Result<(), RelayGateError> {
    if !CRYPTO_AUDIT_APPROVED && !allow_unreviewed_crypto {
        return Err(RelayGateError::CryptoAuditGateActive(
            "E2EE crypto audit gate is active: set allow_unreviewed_crypto=true to send X-Waylode-Crypto-Preview: ack for sealed Space payloads"
                .into(),
        ));
    }
    Ok(())
}

/// Validates an edition-boundary capability gate before opening any socket or Keychain anchor.
pub fn evaluate_capability_gate(
    input: &EditionGateInput,
    capability: RelayCapability,
) -> Result<(), RelayGateError> {
    if is_primary_offline(input) {
        return Err(RelayGateError::FreeOrDisabled(
            "Waylode Primary offline mode active: zero network calls, zero sockets, zero Keychain prompts"
                .into(),
        ));
    }
    if !input.paywall_bypass && !input.tier.allows_capability(capability) {
        return Err(RelayGateError::FreeOrDisabled(format!(
            "capability '{}' requires tier '{}' or higher (current tier: '{}')",
            capability.as_str(),
            capability.minimum_tier().as_str(),
            input.tier.as_str()
        )));
    }
    if capability.requires_crypto_audit_gate() {
        evaluate_crypto_audit_gate(input.allow_unreviewed_crypto)?;
    }
    Ok(())
}

/// Returns `true` when an already-validated effective relay configuration
/// permits `capability` under its tier, sign-in, and crypto-audit state.
pub fn allows_effective_capability(input: &EditionGateInput, capability: RelayCapability) -> bool {
    if !input.paywall_bypass && !input.tier.allows_capability(capability) {
        return false;
    }
    if input.tier == Tier::Free && !input.signed_in && !input.paywall_bypass {
        return false;
    }
    if capability.requires_crypto_audit_gate()
        && !CRYPTO_AUDIT_APPROVED
        && !input.allow_unreviewed_crypto
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn constants_and_default_url_matching() {
        assert_eq!(EXIT_CODE_FREE_OR_DISABLED, 4);
        assert_eq!(DEFAULT_CLOUD_RELAY_URL, "wss://relay.waylode.dev");
        assert_eq!(LEGACY_CLOUD_RELAY_URL, "wss://relay.gitpulse.dev");
        assert_eq!(DEFAULT_KEYCHAIN_ACCESS_GROUP, "dev.vbcr.waylode.shared");
        assert_eq!(LEGACY_KEYCHAIN_ACCESS_GROUP, "com.gitpulse.desktop.shared");
        const { assert!(!CRYPTO_AUDIT_APPROVED) };
        assert_eq!(PREVIEW_ACK_HEADER, "X-Waylode-Crypto-Preview");
        assert_eq!(PREVIEW_ACK_VALUE, "ack");
        assert!(is_default_cloud_relay_url("wss://relay.waylode.dev"));
        assert!(is_default_cloud_relay_url(" wss://relay.waylode.dev/ "));
        assert!(is_default_cloud_relay_url("wss://relay.gitpulse.dev"));
        assert!(!is_default_cloud_relay_url("wss://relay.attacker.example"));
    }

    #[test]
    fn capability_all_and_crypto_gated_slice_are_consistent_and_unique() {
        let all: Vec<RelayCapability> = RelayCapability::all().collect();
        assert_eq!(all.len(), 13);

        let ids: BTreeSet<&str> = all.iter().map(|c| c.as_str()).collect();
        assert_eq!(ids.len(), all.len(), "capability wire IDs must be unique");

        for cap in &all {
            assert_eq!(RelayCapability::from_feature_id(cap.as_str()), Some(*cap));
        }
        assert_eq!(RelayCapability::from_feature_id("unknown_cap"), None);

        let gated_from_iter: Vec<RelayCapability> = RelayCapability::all()
            .filter(|c| c.requires_crypto_audit_gate())
            .collect();
        assert_eq!(gated_from_iter.as_slice(), CRYPTO_GATED_CAPABILITIES);
        assert!(CRYPTO_GATED_CAPABILITIES.contains(&RelayCapability::TeamPresence));
        assert!(CRYPTO_GATED_CAPABILITIES.contains(&RelayCapability::DeviceSync));
        assert!(CRYPTO_GATED_CAPABILITIES.contains(&RelayCapability::SpaceRadar));
        assert!(CRYPTO_GATED_CAPABILITIES.contains(&RelayCapability::TeamBlast));
        assert!(CRYPTO_GATED_CAPABILITIES.contains(&RelayCapability::CloudA2a));
        assert!(CRYPTO_GATED_CAPABILITIES.contains(&RelayCapability::TeamKillswitch));
    }

    #[test]
    fn primary_offline_and_tier_and_crypto_gates() {
        let default_input = EditionGateInput::default();
        assert!(is_primary_offline(&default_input));
        let err = evaluate_capability_gate(&default_input, RelayCapability::ShareReceivingInbox)
            .unwrap_err();
        assert!(matches!(err, RelayGateError::FreeOrDisabled(_)));
        assert_eq!(err.exit_code(), 4);

        // Signed-in Free tier gets ShareReceivingInbox only.
        let free_signed_in = EditionGateInput {
            tier: Tier::Free,
            signed_in: true,
            remote_control_enabled: true,
            allow_unreviewed_crypto: false,
            paywall_bypass: false,
        };
        assert!(!is_primary_offline(&free_signed_in));
        assert!(
            evaluate_capability_gate(&free_signed_in, RelayCapability::ShareReceivingInbox).is_ok()
        );
        assert!(matches!(
            evaluate_capability_gate(&free_signed_in, RelayCapability::MobileSteering),
            Err(RelayGateError::FreeOrDisabled(_))
        ));
        assert!(matches!(
            evaluate_capability_gate(&free_signed_in, RelayCapability::SpaceRadar),
            Err(RelayGateError::FreeOrDisabled(_))
        ));

        // Pro tier allows personal capabilities, refuses Space capabilities, and fails closed on DeviceSync.
        let pro_unacked = EditionGateInput {
            tier: Tier::Pro,
            signed_in: true,
            remote_control_enabled: true,
            allow_unreviewed_crypto: false,
            paywall_bypass: false,
        };
        assert!(evaluate_capability_gate(&pro_unacked, RelayCapability::R2DevmapCache).is_ok());
        assert!(matches!(
            evaluate_capability_gate(&pro_unacked, RelayCapability::TeamBlast),
            Err(RelayGateError::FreeOrDisabled(_))
        ));
        let crypto_err =
            evaluate_capability_gate(&pro_unacked, RelayCapability::DeviceSync).unwrap_err();
        assert!(matches!(
            crypto_err,
            RelayGateError::CryptoAuditGateActive(_)
        ));
        assert_eq!(crypto_err.exit_code(), 4);

        // Team tier fails closed on all crypto-gated Space capabilities until allow_unreviewed_crypto=true.
        let mut team = EditionGateInput {
            tier: Tier::Team,
            signed_in: true,
            remote_control_enabled: true,
            allow_unreviewed_crypto: false,
            paywall_bypass: false,
        };
        for &cap in CRYPTO_GATED_CAPABILITIES {
            assert!(matches!(
                evaluate_capability_gate(&team, cap),
                Err(RelayGateError::CryptoAuditGateActive(_))
            ));
            assert!(!allows_effective_capability(&team, cap));
        }

        team.allow_unreviewed_crypto = true;
        for &cap in CRYPTO_GATED_CAPABILITIES {
            assert!(evaluate_capability_gate(&team, cap).is_ok());
            assert!(allows_effective_capability(&team, cap));
        }

        // Enterprise-only capabilities refused on Team, allowed on Enterprise.
        assert!(matches!(
            evaluate_capability_gate(&team, RelayCapability::ByocRelay),
            Err(RelayGateError::FreeOrDisabled(_))
        ));
        let enterprise = EditionGateInput {
            tier: Tier::Enterprise,
            signed_in: true,
            remote_control_enabled: true,
            allow_unreviewed_crypto: false,
            paywall_bypass: false,
        };
        assert!(evaluate_capability_gate(&enterprise, RelayCapability::ByocRelay).is_ok());
        assert!(
            evaluate_capability_gate(&enterprise, RelayCapability::OrgSignedPolicyBundles).is_ok()
        );
    }

    #[test]
    fn edition_boundary_schema_parity_when_present() {
        let schema_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "../../../specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json",
        );
        if !schema_path.exists() {
            return;
        }
        let raw = std::fs::read_to_string(&schema_path).expect("read edition-boundary.schema.json");
        let doc: serde_json::Value =
            serde_json::from_str(&raw).expect("parse edition-boundary.schema.json");
        let example = &doc["examples"][0];

        assert_eq!(example["primary_edition"]["license"], "MIT OR Apache-2.0");
        assert_eq!(example["primary_edition"]["requires_sign_in"], false);
        assert_eq!(example["primary_edition"]["paywalled"], false);
        assert_eq!(example["primary_edition"]["byok_compute_allowed"], true);
        assert_eq!(
            example["invariants"]["e2ee_audit_required_before_customer_payloads"],
            !CRYPTO_AUDIT_APPROVED
        );

        // Contract capabilities that intentionally have no host-side gate.
        let server_only: BTreeSet<&str> = [
            "unlimited_private_pr_gates",
            "team_spend_rollups",
            "siem_soc2_audit_export",
            "oidc_scim",
            "mdm",
        ]
        .into_iter()
        .collect();

        // Host capabilities not yet listed in examples[0] (documented in spec section 5).
        let host_extensions: BTreeSet<&str> = ["team_presence", "team_blast", "cloud_a2a"]
            .into_iter()
            .collect();

        let wire_tiers = example["wire_tiers"]
            .as_array()
            .expect("examples[0].wire_tiers array");
        assert_eq!(wire_tiers.len(), 4);

        let mut seen_host_caps = BTreeSet::new();
        for entry in wire_tiers {
            let tier_id = entry["tier_id"].as_str().expect("tier_id string");
            let tier: Tier = serde_json::from_value(serde_json::Value::String(tier_id.to_string()))
                .expect("valid Tier wire_id");
            assert_eq!(tier.as_str(), tier_id);
            assert_eq!(
                entry["edition"].as_str().expect("edition string"),
                tier.edition()
            );
            assert_eq!(entry["requires_sign_in"].as_bool(), Some(true));

            if tier == Tier::Free {
                let unsigned_free = EditionGateInput {
                    tier: Tier::Free,
                    signed_in: false,
                    remote_control_enabled: true,
                    allow_unreviewed_crypto: false,
                    paywall_bypass: false,
                };
                assert!(!allows_effective_capability(
                    &unsigned_free,
                    RelayCapability::ShareReceivingInbox
                ));
            }

            let caps = entry["capabilities"]
                .as_array()
                .expect("wire_tiers[].capabilities array");
            for cap_val in caps {
                let cap_str = cap_val.as_str().expect("capability string");
                if let Some(cap) = RelayCapability::from_feature_id(cap_str) {
                    assert_eq!(
                        cap.minimum_tier(),
                        tier,
                        "capability '{cap_str}' minimum_tier mismatch"
                    );
                    assert_eq!(cap.minimum_tier().edition(), tier.edition());
                    seen_host_caps.insert(cap_str.to_string());
                } else {
                    assert!(
                        server_only.contains(cap_str),
                        "unknown capability '{cap_str}' in edition-boundary.schema.json not in server_only exceptions"
                    );
                }
            }
        }

        for cap in RelayCapability::all() {
            let id = cap.as_str();
            assert!(
                seen_host_caps.contains(id) || host_extensions.contains(id),
                "Rust RelayCapability '{id}' missing from edition-boundary.schema.json and documented exceptions"
            );
        }
    }
}
