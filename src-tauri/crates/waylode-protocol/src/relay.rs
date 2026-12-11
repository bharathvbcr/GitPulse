//! Canonical relay defaults, subscription tiers, edition-boundary capabilities,
//! stream capability negotiation tokens, and mailbox [`EnvelopeProvenance`]
//! shared across Primary (`GitPulse`), Labs (`GitPulse-labs`), and `gitpulse-relay`.

use serde::{Deserialize, Serialize};

/// Default cloud relay WebSocket URL for `pro`, `team`, and `enterprise` tiers.
pub const DEFAULT_CLOUD_RELAY_URL: &str = "wss://relay.waylode.dev";

/// Legacy GitPulse cloud relay WebSocket URL accepted for backwards compatibility.
pub const LEGACY_CLOUD_RELAY_URL: &str = "wss://relay.gitpulse.dev";

/// HTTP header used to advertise client SSE stream capabilities on `/v1/spaces/{id}/stream`.
pub const STREAM_CAPABILITIES_HEADER: &str = "X-Waylode-Stream-Capabilities";

/// Stream capability: incremental `presence_delta` frames on `/v1/spaces/{id}/stream`.
pub const STREAM_CAP_PRESENCE_DELTA: &str = "presence_delta";

/// Stream capability: incremental `task_share_delta` wakeup frames on `/v1/spaces/{id}/stream`.
pub const STREAM_CAP_TASK_SHARE_DELTA: &str = "task_share_delta";

/// Stream capability: dedicated E2EE Cloud A2A envelope/receipt events.
pub const STREAM_CAP_CLOUD_A2A: &str = "cloud_a2a";

/// Stream capability: salted symbol (`gitpulse-symbol-v1`) and 1-hop CSR edge
/// (`gitpulse-edge-v1`) semantic presence digests.
pub const STREAM_CAP_SEMANTIC_PRESENCE: &str = "semantic_presence";

/// Stream capability: declared intent claim notices (`claimed_file_hashes`,
/// `claimed_symbol_hashes`, `claimed_edge_hashes`).
pub const STREAM_CAP_CLAIM_NOTICES: &str = "claim_notices";

/// Returns `true` when `raw` matches either [`DEFAULT_CLOUD_RELAY_URL`] or
/// [`LEGACY_CLOUD_RELAY_URL`] (ignoring leading/trailing whitespace and trailing `/`).
pub fn is_default_cloud_relay_url(raw: &str) -> bool {
    let trimmed = raw.trim().trim_end_matches('/');
    trimmed == DEFAULT_CLOUD_RELAY_URL || trimmed == LEGACY_CLOUD_RELAY_URL
}

/// Wire tier identifiers matching `gitpulse-relay`'s `internal/entitlements`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    /// Local-only Primary tier; never opens relay sockets.
    #[default]
    Free,
    /// Individual Labs tier (device sync, mobile steering, task sharing).
    Pro,
    /// Team Spaces tier (Space radar, presence, blast, Cloud A2A, killswitch).
    Team,
    /// Organization tier (signed policy bundles, BYOC relay).
    Enterprise,
}

impl Tier {
    /// Canonical lowercase wire representation of this tier.
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Free => "free",
            Tier::Pro => "pro",
            Tier::Team => "team",
            Tier::Enterprise => "enterprise",
        }
    }

    /// Edition name (`"primary"` for Free, `"labs"` for paid tiers).
    pub fn edition(self) -> &'static str {
        match self {
            Tier::Free => "primary",
            Tier::Pro | Tier::Team | Tier::Enterprise => "labs",
        }
    }

    /// Returns `true` when remote control relay hosting is permitted on this tier.
    pub fn allows_remote_control(self) -> bool {
        matches!(self, Tier::Pro | Tier::Team | Tier::Enterprise)
    }

    /// Returns `true` when Team Space Labs features are permitted on this tier.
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

/// Explicit capability gates matching
/// `specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayCapability {
    /// Receiving shared tasks in the inbox (available on all tiers).
    ShareReceivingInbox,
    /// Cross-device encrypted sync.
    DeviceSync,
    /// Outbound E2EE task sharing.
    TaskSharing,
    /// R2-backed DevMap index cache.
    R2DevmapCache,
    /// Mobile Noise-IK remote steering and approvals.
    MobileSteering,
    /// Private PR policy gates.
    PrivatePrGates,
    /// Space collision radar.
    SpaceRadar,
    /// Live Team Collision Radar presence stream.
    TeamPresence,
    /// Space-wide blast radius aggregation.
    TeamBlast,
    /// Dedicated E2EE cross-machine Cloud A2A channel (`/v1/spaces/{id}/a2a`).
    CloudA2a,
    /// Signed emergency pause / team killswitch.
    TeamKillswitch,
    /// Organization-signed offline policy bundles.
    OrgSignedPolicyBundles,
    /// Bring-your-own-cloud custom relay URL.
    ByocRelay,
}

impl RelayCapability {
    /// Canonical wire identifier for this capability.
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

    /// Returns `true` when this capability carries sealed E2EE customer payloads
    /// and must fail closed behind `CRYPTO_AUDIT_APPROVED` or explicit preview ack.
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

    /// Minimum subscription tier required for this capability.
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

/// Who originated a mailbox envelope, governing whether delivery frames it as
/// human-confirmed instructions, host-governor Manvi steward guidance, or
/// untrusted peer-agent / Space output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EnvelopeProvenance {
    /// Directly confirmed by the local human operator.
    HumanConfirmed,
    /// Local peer agent on the same host's `agent_bus`.
    PeerAgent {
        /// Unique message identifier on the bus.
        msg_id: String,
        /// Originating peer identifier.
        from_peer: String,
        /// Agent provider (`claude`, `codex`, `agy`, etc.).
        provider: String,
        /// Originating branch name, if known.
        #[serde(default)]
        branch: String,
        /// Conversation thread key.
        #[serde(default)]
        thread_key: String,
        /// Current hop count (`>= 1`).
        hop: u32,
        /// Maximum allowed automatic wake hops.
        max_hops: u32,
        /// True when the inline mailbox body was truncated to a bus pointer.
        #[serde(default)]
        truncated_in_bus: bool,
        /// Repository root path on this host.
        #[serde(default)]
        repo_root: String,
    },
    /// Cross-teammate Cloud A2A envelope received over Waylode Labs `/v1/spaces/{id}/a2a`.
    /// Never promotable to `HumanConfirmed` or `SystemSteward`.
    TeammatePeerAgent {
        /// Unique message identifier.
        msg_id: String,
        /// Team Space identifier.
        space_id: String,
        /// Verified sender account identifier.
        from_member: String,
        /// Verified sender device identifier.
        from_device: String,
        /// Sender peer identifier inside the E2EE payload.
        from_peer: String,
        /// Sender agent provider.
        provider: String,
        /// Optional branch hint from the E2EE payload.
        #[serde(default)]
        branch: String,
        /// Optional conversation thread key.
        #[serde(default)]
        thread_key: String,
        /// Current hop count (`>= 1`).
        hop: u32,
        /// Maximum allowed hops (`hop < max_hops` required to wake).
        max_hops: u32,
        /// Optional typed handoff identifier.
        #[serde(default)]
        handoff_id: String,
        /// Explicit host opt-in permitting wake (`false` by default).
        #[serde(default)]
        allow_auto_wake: bool,
        /// Repository root path on the receiving host.
        #[serde(default)]
        repo_root: String,
    },
    /// Host-governor Manvi steward advisory directive (never wakes idle sessions).
    SystemSteward {
        /// Unique directive identifier.
        msg_id: String,
        /// Steward model name.
        model: String,
        /// Steward operating mode.
        mode: String,
        /// Steward policy tier.
        tier: String,
        /// Target binding identifier.
        binding: String,
        /// Repository root path on this host.
        #[serde(default)]
        repo_root: String,
        /// Associated `agent_bus` sequence number.
        #[serde(default)]
        bus_seq: u64,
    },
    /// Message bridged from an E2EE Team Space chat channel; treated strictly as
    /// non-waking untrusted peer-human input (never `HumanConfirmed`).
    UntrustedSpacePeer {
        /// Team Space identifier.
        space_id: String,
        /// Space channel identifier.
        channel_id: String,
        /// Channel message sequence number.
        seq: u64,
        /// Verified sender account identifier.
        sender_account: String,
        /// Verified sender device identifier.
        sender_device_id: String,
        /// Repository root path on this host.
        #[serde(default)]
        repo_root: String,
    },
}

impl EnvelopeProvenance {
    /// Whether delivering this envelope may wake or continue a host that is idle.
    ///
    /// - `HumanConfirmed`: always `true`.
    /// - `PeerAgent`: `true` only while `hop < max_hops`.
    /// - `TeammatePeerAgent`: `true` only when `allow_auto_wake && hop < max_hops`.
    /// - `SystemSteward` and `UntrustedSpacePeer`: always `false`.
    pub fn can_wake(&self) -> bool {
        match self {
            Self::HumanConfirmed => true,
            Self::PeerAgent { hop, max_hops, .. } => hop < max_hops,
            Self::TeammatePeerAgent {
                allow_auto_wake,
                hop,
                max_hops,
                ..
            } => *allow_auto_wake && hop < max_hops,
            Self::SystemSteward { .. } | Self::UntrustedSpacePeer { .. } => false,
        }
    }

    /// Returns `true` strictly for [`EnvelopeProvenance::HumanConfirmed`].
    /// Peer, teammate, steward, and Space chat envelopes can never be promoted.
    pub fn is_human_confirmed(&self) -> bool {
        matches!(self, Self::HumanConfirmed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_and_legacy_relay_urls_are_recognized() {
        assert_eq!(DEFAULT_CLOUD_RELAY_URL, "wss://relay.waylode.dev");
        assert_eq!(LEGACY_CLOUD_RELAY_URL, "wss://relay.gitpulse.dev");
        assert!(is_default_cloud_relay_url("wss://relay.waylode.dev"));
        assert!(is_default_cloud_relay_url("wss://relay.waylode.dev/"));
        assert!(is_default_cloud_relay_url("  wss://relay.gitpulse.dev/ "));
        assert!(!is_default_cloud_relay_url("wss://byoc.example.com"));
    }

    #[test]
    fn cloud_a2a_capability_requires_team_tier_and_crypto_audit_gate() {
        assert_eq!(RelayCapability::CloudA2a.as_str(), "cloud_a2a");
        assert_eq!(RelayCapability::CloudA2a.minimum_tier(), Tier::Team);
        assert!(RelayCapability::CloudA2a.requires_crypto_audit_gate());
        assert!(!Tier::Free.allows_capability(RelayCapability::CloudA2a));
        assert!(!Tier::Pro.allows_capability(RelayCapability::CloudA2a));
        assert!(Tier::Team.allows_capability(RelayCapability::CloudA2a));
        assert!(Tier::Enterprise.allows_capability(RelayCapability::CloudA2a));
    }

    #[test]
    fn provenance_wake_and_non_promotion_invariants() {
        assert!(EnvelopeProvenance::HumanConfirmed.can_wake());
        assert!(EnvelopeProvenance::HumanConfirmed.is_human_confirmed());

        let space_peer = EnvelopeProvenance::UntrustedSpacePeer {
            space_id: "sp_1".into(),
            channel_id: "ch_1".into(),
            seq: 7,
            sender_account: "gh:1".into(),
            sender_device_id: "dev_1".into(),
            repo_root: "/repo".into(),
        };
        assert!(!space_peer.can_wake());
        assert!(!space_peer.is_human_confirmed());

        let teammate_no_wake = EnvelopeProvenance::TeammatePeerAgent {
            msg_id: "m1".into(),
            space_id: "sp_1".into(),
            from_member: "gh:2".into(),
            from_device: "dev_2".into(),
            from_peer: "claude-a".into(),
            provider: "claude".into(),
            branch: "main".into(),
            thread_key: "t1".into(),
            hop: 1,
            max_hops: 6,
            handoff_id: "ho_1".into(),
            allow_auto_wake: false,
            repo_root: "/repo".into(),
        };
        assert!(!teammate_no_wake.can_wake());
        assert!(!teammate_no_wake.is_human_confirmed());

        let mut teammate_wake = teammate_no_wake.clone();
        if let EnvelopeProvenance::TeammatePeerAgent {
            allow_auto_wake, ..
        } = &mut teammate_wake
        {
            *allow_auto_wake = true;
        }
        assert!(teammate_wake.can_wake());

        if let EnvelopeProvenance::TeammatePeerAgent { hop, .. } = &mut teammate_wake {
            *hop = 6;
        }
        assert!(!teammate_wake.can_wake());
    }
}
