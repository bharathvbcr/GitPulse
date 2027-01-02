//! Custom Rust auto-updater engine with signed 4-channel manifests,
//! `rustls`-backed HTTPS downloads, Labs account entitlement gating,
//! track-aware downgrade policy, private staging (`0700`/`0600`, `O_NOFOLLOW`),
//! platform-specific atomic swap helpers, automatic rollback on launch failure,
//! enterprise `policy.json` fail-closed enforcement, and `waylode-ptyd`
//! busy-gated restart readiness.
//!
//! - Standardized on four canonical release channels:
//!   `oss-stable`, `oss-beta`, `labs-stable`, `labs-beta`.
//!   Legacy aliases (`stable`, `beta`, `labs`, `preview`, `nightly`) normalize
//!   transparently on load.
//! - Channel preference is persisted atomically under `~/.config/waylode/channel.json`
//!   with `0600` permissions and `O_NOFOLLOW` symlink refusal.
//! - Signed `update-channels/<channel>.json` manifests are verified against the
//!   compiled-in production Ed25519 minisign public key (`EMBEDDED_UPDATER_PUBKEY`
//!   matching `src-tauri/tauri.conf.json`). Placeholder test keys (`WAYLODE1`) are
//!   refused in production config.
//! - Labs channels (`labs-stable`, `labs-beta`) require a verified Labs account
//!   entitlement before manifest fetch or payload staging.
//! - Track-aware downgrade policy permits explicit user-confirmed or
//!   entitlement-revoked Labs-to-OSS downgrades while blocking accidental
//!   same-track downgrades.
//! - Verified payloads are staged privately (`0700` dir, `0600` files,
//!   `O_NOFOLLOW`, disk-space pre-check) and verified with both SHA-256 and
//!   minisign Ed25519 signatures before touching the installed binary.
//! - Platform-specific atomic swap helpers handle macOS `.app` bundles
//!   (preserving Gatekeeper/notarization metadata), Windows NSIS/MSI installers
//!   (Authenticode/elevation metadata), and Linux AppImages (`0755` executable),
//!   with automatic rollback if the post-swap launch health check fails.
//!   Package-managed `.deb`/`.rpm` and macOS translocated installs are refused
//!   for self-swap.

use crate::enterprise_policy::{load_enterprise_policy, PolicyLoadOutcome};
use base64::Engine;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

/// Upstream repository URL from `Cargo.toml` (`https://github.com/bharathvbcr/WayLode`),
/// so update endpoints cannot drift from the primary release repository.
pub const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY");

/// Version of the running build.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Rolling GitHub release tag hosting `<channel>.json` manifests.
pub const UPDATE_CHANNELS_TAG: &str = "update-channels";

/// Expected `waylode` extension and `meta` schema version.
pub const WAYLODE_MANIFEST_SCHEMA: u32 = 1;

/// Embedded production Ed25519 minisign public key matching
/// `src-tauri/tauri.conf.json` (`plugins.updater.pubkey`).
/// Key ID: `134CAE792A6B5409`: the unified release key, whose private half is
/// the `release-signing` environment's `TAURI_SIGNING_PRIVATE_KEY`.
pub const EMBEDDED_UPDATER_PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDEzNENBRTc5MkE2QjU0MDkKUldRSlZHc3FlYTVNRStGdXNYNWEvT29pTTR1cGs0ampKWHRrVzlYOFZ6QnM3UFR6bExqM3ZnL2gK";

/// Peer edition / bridge rotation minisign public key matching
/// `src-tauri/tauri.conf.json` (`plugins.updater.nextPubkey`).
/// Key ID: `6B37F0E13B68AD97` (legacy Waylode Labs release key), enabling
/// zero-downtime bridge rotation to unified key `134CAE792A6B5409` and in-place
/// OSS-to-Labs upgrades without weakening signature verification.
pub const EMBEDDED_UPDATER_NEXT_PUBKEY: Option<&str> = Some("dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDZCMzdGMEUxM0I2OEFEOTcKUldTWHJXZzc0ZkEzYTdBcHBOZUhRYjlRdTRpQ0R4MDB2MFZNT3hBd0M1QjZrc0Y1bDRnSWJxYkkK");

/// Environment variable specifying the Waylode entitlement broker HTTPS origin
/// used for authenticated Labs channel entitlement checks, manifests, and
/// short-lived pre-signed downloads.
pub const ENV_UPDATER_BROKER_URL: &str = "WAYLODE_UPDATER_BROKER_URL";

/// Environment variable carrying the Waylode account session Bearer token when
/// querying the entitlement broker from open-source Waylode.
pub const ENV_ACCOUNT_SESSION_TOKEN: &str = "WAYLODE_ACCOUNT_SESSION_TOKEN";

/// Configuration for querying the Waylode entitlement broker over HTTPS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdaterBrokerConfig {
    pub base_url: String,
    pub bearer_token: String,
}

impl UpdaterBrokerConfig {
    /// Constructs a validated broker config, requiring an HTTPS origin and
    /// non-empty Bearer token.
    pub fn new(
        base_url: impl Into<String>,
        bearer_token: impl Into<String>,
    ) -> Result<Self, UpdaterError> {
        let validated = validate_https_url(base_url.into().trim())?;
        let trimmed_origin = validated.trim_end_matches('/').to_string();
        let token = bearer_token.into().trim().to_string();
        if token.is_empty() || token.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(UpdaterError::EntitlementRequired {
                channel: ReleaseChannel::LabsStable,
                reason: "invalid entitlement broker session token".to_string(),
            });
        }
        Ok(Self {
            base_url: trimmed_origin,
            bearer_token: token,
        })
    }
}

/// Returns the validated HTTPS entitlement broker origin from
/// [`ENV_UPDATER_BROKER_URL`], if configured.
pub fn configured_broker_origin() -> Option<String> {
    let raw = std::env::var(ENV_UPDATER_BROKER_URL).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    validate_https_url(trimmed)
        .ok()
        .map(|u| u.trim_end_matches('/').to_string())
}

/// Returns the configured [`UpdaterBrokerConfig`] from environment variables
/// when both [`ENV_UPDATER_BROKER_URL`] and [`ENV_ACCOUNT_SESSION_TOKEN`] are
/// present and valid.
pub fn configured_broker_config() -> Option<UpdaterBrokerConfig> {
    let base = configured_broker_origin()?;
    let token = std::env::var(ENV_ACCOUNT_SESSION_TOKEN).ok()?;
    UpdaterBrokerConfig::new(base, token).ok()
}

/// Production minisign keyring supporting zero-downtime key rotation with an
/// `active` key and an optional `next` rotation key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdaterKeyring {
    pub active: String,
    pub next: Option<String>,
}

impl UpdaterKeyring {
    /// Constructs a production keyring, verifying that both `active` and any
    /// `next` key are valid non-placeholder Ed25519 minisign public keys.
    pub fn new(active: impl Into<String>, next: Option<String>) -> Result<Self, UpdaterError> {
        let active = active.into().trim().to_string();
        assert_not_placeholder_pubkey(&active)?;
        let next = match next {
            Some(raw) => {
                let trimmed = raw.trim().to_string();
                if trimmed.is_empty() {
                    None
                } else {
                    assert_not_placeholder_pubkey(&trimmed)?;
                    Some(trimmed)
                }
            }
            None => None,
        };
        Ok(Self { active, next })
    }

    /// Constructs a single-key production keyring.
    pub fn single(active: impl Into<String>) -> Result<Self, UpdaterError> {
        Self::new(active, None)
    }

    /// Internal helper for callers supplying an explicit verification key
    /// (including unit-test keys) without re-running production placeholder checks.
    pub(crate) fn from_verification_key(active: &str) -> Self {
        Self {
            active: active.trim().to_string(),
            next: None,
        }
    }

    /// Returns all configured public keys in verification order (`active`, then `next`).
    pub fn keys(&self) -> Vec<&str> {
        let mut out = vec![self.active.as_str()];
        if let Some(ref next) = self.next {
            if !next.is_empty() {
                out.push(next.as_str());
            }
        }
        out
    }
}

/// Synthetic placeholder key IDs (`WAYLODE1` in big-endian or little-endian)
/// that must never be accepted in compiled production updater config.
const PLACEHOLDER_KEY_ID_BE: [u8; 8] = *b"WAYLODE1";
const PLACEHOLDER_KEY_ID_LE: [u8; 8] = [0x31, 0x45, 0x44, 0x4F, 0x4C, 0x59, 0x41, 0x57];

/// OS keychain service identifiers preserved across unified Waylode upgrades.
pub const KEYCHAIN_PRESERVED_SERVICES: &[&str] = &[
    "dev.vbcr.waylode.team-space-key",
    "dev.vbcr.waylode.org-policy-key",
    "dev.vbcr.waylode.siem-sink-cred",
    "dev.vbcr.waylode.vault-master",
    "com.gitpulse.remote.signing",
];

/// HTTP request timeout for fetching a signed channel manifest.
const MANIFEST_FETCH_TIMEOUT: Duration = Duration::from_secs(15);

/// HTTP request timeout for downloading a verified update payload.
const PAYLOAD_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);

/// Maximum update payload size accepted by the downloader (512 MiB).
pub const MAX_PAYLOAD_BYTES: u64 = 512 * 1024 * 1024;

/// Minimum free disk-space headroom beyond `2 * payload_size` (16 MiB).
const MIN_DISK_HEADROOM_BYTES: u64 = 16 * 1024 * 1024;

/// Staged metadata filename inside the private updater staging directory.
pub const STAGED_UPDATE_META_FILE: &str = "staged-update.json";

/// Swap journal filename inside the private updater staging directory.
pub const SWAP_JOURNAL_FILE: &str = "swap-state.json";

/// Product release track (`oss` vs `labs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseTrack {
    Oss,
    Labs,
}

impl ReleaseTrack {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Oss => "oss",
            Self::Labs => "labs",
        }
    }
}

/// Canonical four-channel release model:
/// - `oss-stable` (legacy alias: `stable`)
/// - `oss-beta` (legacy alias: `beta`)
/// - `labs-stable` (legacy aliases: `labs`, `preview`)
/// - `labs-beta` (legacy alias: `nightly`)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReleaseChannel {
    #[default]
    OssStable,
    OssBeta,
    LabsStable,
    LabsBeta,
}

impl ReleaseChannel {
    /// Legacy compatibility constants so existing callers continue compiling.
    #[allow(non_upper_case_globals)]
    pub const Stable: Self = Self::OssStable;
    #[allow(non_upper_case_globals)]
    pub const Beta: Self = Self::OssBeta;
    #[allow(non_upper_case_globals)]
    pub const Labs: Self = Self::LabsStable;
    #[allow(non_upper_case_globals)]
    pub const Nightly: Self = Self::LabsBeta;

    /// Canonical 4-channel name (`oss-stable`, `oss-beta`, `labs-stable`, `labs-beta`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OssStable => "oss-stable",
            Self::OssBeta => "oss-beta",
            Self::LabsStable => "labs-stable",
            Self::LabsBeta => "labs-beta",
        }
    }

    /// Legacy channel alias (`stable`, `beta`, `labs`, `nightly`).
    pub fn legacy_str(self) -> &'static str {
        match self {
            Self::OssStable => "stable",
            Self::OssBeta => "beta",
            Self::LabsStable => "labs",
            Self::LabsBeta => "nightly",
        }
    }

    /// Product track (`Oss` or `Labs`) for entitlement and downgrade checks.
    pub fn track(self) -> ReleaseTrack {
        match self {
            Self::OssStable | Self::OssBeta => ReleaseTrack::Oss,
            Self::LabsStable | Self::LabsBeta => ReleaseTrack::Labs,
        }
    }

    /// Returns `true` when subscribing to or fetching this channel requires a
    /// verified Labs account entitlement.
    pub fn requires_labs_entitlement(self) -> bool {
        self.track() == ReleaseTrack::Labs
    }

    /// Parses canonical (`oss-stable`, `oss-beta`, `labs-stable`, `labs-beta`)
    /// or legacy (`stable`, `beta`, `labs`, `preview`, `nightly`) channel names.
    pub fn parse(raw: &str) -> Result<Self, UpdaterError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "oss-stable" | "stable" => Ok(Self::OssStable),
            "oss-beta" | "beta" => Ok(Self::OssBeta),
            "labs-stable" | "labs" | "preview" => Ok(Self::LabsStable),
            "labs-beta" | "nightly" => Ok(Self::LabsBeta),
            other => Err(UpdaterError::InvalidChannel(other.to_string())),
        }
    }

    /// Maps the legacy boolean "include beta releases" UI preference onto a
    /// standardized [`ReleaseChannel`].
    pub fn from_include_betas(include_betas: bool) -> Self {
        if include_betas {
            Self::OssBeta
        } else {
            Self::OssStable
        }
    }

    /// Whether a build published on `manifest_channel` is eligible for a user
    /// subscribed to `self`:
    /// - `oss-stable` accepts only `oss-stable`
    /// - `oss-beta` accepts `oss-stable` and `oss-beta`
    /// - `labs-stable` accepts `oss-stable` and `labs-stable`
    /// - `labs-beta` accepts `oss-stable`, `oss-beta`, `labs-stable`, and `labs-beta`
    pub fn accepts(self, manifest_channel: Self) -> bool {
        match self {
            Self::OssStable => matches!(manifest_channel, Self::OssStable),
            Self::OssBeta => matches!(manifest_channel, Self::OssStable | Self::OssBeta),
            Self::LabsStable => matches!(manifest_channel, Self::OssStable | Self::LabsStable),
            Self::LabsBeta => true,
        }
    }

    /// Returns the HTTPS manifest endpoint URL for this channel.
    pub fn manifest_url(self, custom_base_url: Option<&str>) -> String {
        if let Some(base) = custom_base_url {
            format!("{}/{}.json", base.trim_end_matches('/'), self.as_str())
        } else {
            format!(
                "{}/releases/download/{UPDATE_CHANNELS_TAG}/{}.json",
                REPOSITORY_URL.trim_end_matches(".git"),
                self.as_str()
            )
        }
    }
}

impl fmt::Display for ReleaseChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for ReleaseChannel {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ReleaseChannel {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Verified Labs account entitlement state consulted before fetching or staging
/// `labs-stable` or `labs-beta` updates.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LabsEntitlementState {
    /// Account holds a verified, active Labs entitlement.
    Entitled {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_at_unix: Option<u64>,
    },
    /// Account is not entitled to Labs builds.
    NotEntitled { reason: String },
    /// Previously granted Labs entitlement was revoked; triggers safe Labs-to-OSS fallback.
    Revoked { reason: String },
}

impl LabsEntitlementState {
    pub fn is_entitled(&self, now_unix: u64) -> bool {
        match self {
            Self::Entitled {
                expires_at_unix, ..
            } => expires_at_unix.is_none_or(|exp| exp > now_unix),
            Self::NotEntitled { .. } | Self::Revoked { .. } => false,
        }
    }

    pub fn denial_reason(&self, now_unix: u64) -> Option<String> {
        match self {
            Self::Entitled {
                expires_at_unix: Some(exp),
                ..
            } if *exp <= now_unix => Some("Labs entitlement lease has expired".to_string()),
            Self::Entitled { .. } => None,
            Self::NotEntitled { reason } | Self::Revoked { reason } => Some(reason.clone()),
        }
    }
}

/// Filename under `~/.config/waylode/` storing an optional signed compact JWS
/// Labs entitlement token for OSS-to-Labs in-place channel switching.
pub const LABS_ENTITLEMENT_TOKEN_FILE: &str = "labs-entitlement.token";

/// Maximum accepted byte length of a signed Labs entitlement token.
pub const MAX_LABS_ENTITLEMENT_TOKEN_BYTES: usize = 8 * 1024;

/// Maximum accepted lifetime (`exp - iat`) of a signed Labs entitlement token (30 days).
pub const MAX_LABS_ENTITLEMENT_TOKEN_TTL_SECS: u64 = 30 * 86_400;

/// Allowed clock skew when validating `iat` on a signed Labs entitlement token (5 minutes).
const LABS_ENTITLEMENT_CLOCK_SKEW_SECS: u64 = 300;

/// Claims carried inside a signed RFC 8037 EdDSA (`Ed25519`) compact JWS Labs
/// entitlement token used by OSS builds to authorize switching to `labs-*`
/// channels without bundling the full cloud account service.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LabsEntitlementTokenClaims {
    pub sub: String,
    pub labs: bool,
    pub iat: u64,
    pub exp: u64,
    #[serde(default)]
    pub revoked: bool,
}

#[derive(Debug, Deserialize)]
struct LabsEntitlementJwsHeader {
    alg: String,
    #[serde(default)]
    crit: Option<serde_json::Value>,
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex.trim().as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = (bytes[i * 2] as char).to_digit(16)?;
        let lo = (bytes[i * 2 + 1] as char).to_digit(16)?;
        *slot = ((hi << 4) | lo) as u8;
    }
    if out == [0u8; 32] {
        return None;
    }
    Some(out)
}

/// Returns the pinned Ed25519 verifying keys trusted for signed Labs
/// entitlement tokens in OSS builds.
///
/// Uses `WAYLODE_RELAY_ROOT_PUBKEY_HEX` when injected at build time, plus the
/// Ed25519 verifying keys from [`compiled_updater_keyring`].
pub fn compiled_labs_entitlement_verifying_keys() -> Vec<VerifyingKey> {
    let mut keys = Vec::new();
    if let Some(hex) = option_env!("WAYLODE_RELAY_ROOT_PUBKEY_HEX") {
        if let Some(raw) = decode_hex_32(hex) {
            if let Ok(vk) = VerifyingKey::from_bytes(&raw) {
                keys.push(vk);
            }
        }
    }
    if let Ok(keyring) = compiled_updater_keyring() {
        for pubkey_b64 in keyring.keys() {
            if let Ok((_, raw)) = parse_minisign_pubkey(pubkey_b64) {
                if let Ok(vk) = VerifyingKey::from_bytes(&raw) {
                    if !keys.contains(&vk) {
                        keys.push(vk);
                    }
                }
            }
        }
    }
    keys
}

/// Verifies a compact RFC 8037 EdDSA (`Ed25519`) JWS Labs entitlement token
/// (`header.payload.signature`) against `verifying_keys` at `now_unix`.
///
/// Always fails closed to [`LabsEntitlementState::NotEntitled`] on any
/// structural, algorithm, signature, or lifetime error, and returns
/// [`LabsEntitlementState::Revoked`] when a validly signed token carries
/// `revoked: true`.
pub fn verify_labs_entitlement_token_with_keys(
    token: &str,
    verifying_keys: &[VerifyingKey],
    now_unix: u64,
) -> LabsEntitlementState {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return LabsEntitlementState::NotEntitled {
            reason: "Labs channels require a verified Waylode Labs account entitlement".to_string(),
        };
    }
    if trimmed.len() > MAX_LABS_ENTITLEMENT_TOKEN_BYTES {
        return LabsEntitlementState::NotEntitled {
            reason: "Labs entitlement token exceeds maximum allowed size".to_string(),
        };
    }
    if verifying_keys.is_empty() {
        return LabsEntitlementState::NotEntitled {
            reason: "no trusted verifying keys configured for Labs entitlement tokens".to_string(),
        };
    }

    let mut parts = trimmed.split('.');
    let (Some(header_b64), Some(payload_b64), Some(sig_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return LabsEntitlementState::NotEntitled {
            reason: "malformed Labs entitlement token".to_string(),
        };
    };

    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let decode_canonical = |segment: &str| -> Option<Vec<u8>> {
        if segment.is_empty() || segment.contains('=') {
            return None;
        }
        let decoded = b64.decode(segment).ok()?;
        if b64.encode(&decoded) != segment {
            return None;
        }
        Some(decoded)
    };

    let (Some(header_bytes), Some(payload_bytes), Some(sig_bytes)) = (
        decode_canonical(header_b64),
        decode_canonical(payload_b64),
        decode_canonical(sig_b64),
    ) else {
        return LabsEntitlementState::NotEntitled {
            reason: "invalid base64url encoding in Labs entitlement token".to_string(),
        };
    };

    let header: LabsEntitlementJwsHeader = match serde_json::from_slice(&header_bytes) {
        Ok(h) => h,
        Err(_) => {
            return LabsEntitlementState::NotEntitled {
                reason: "invalid Labs entitlement token header".to_string(),
            }
        }
    };
    if header.alg != "EdDSA" || header.crit.is_some() {
        return LabsEntitlementState::NotEntitled {
            reason: "unsupported Labs entitlement token algorithm or critical header".to_string(),
        };
    }

    let sig_array: [u8; 64] = match sig_bytes.try_into() {
        Ok(arr) => arr,
        Err(_) => {
            return LabsEntitlementState::NotEntitled {
                reason: "invalid Ed25519 signature length in Labs entitlement token".to_string(),
            }
        }
    };
    let signature = Signature::from_bytes(&sig_array);
    let signing_input = format!("{header_b64}.{payload_b64}");

    let verified = verifying_keys.iter().any(|vk| {
        vk.verify_strict(signing_input.as_bytes(), &signature)
            .is_ok()
    });
    if !verified {
        return LabsEntitlementState::NotEntitled {
            reason: "Labs entitlement token signature verification failed".to_string(),
        };
    }

    let claims: LabsEntitlementTokenClaims = match serde_json::from_slice(&payload_bytes) {
        Ok(c) => c,
        Err(_) => {
            return LabsEntitlementState::NotEntitled {
                reason: "invalid Labs entitlement token claims".to_string(),
            }
        }
    };

    if claims.sub.trim().is_empty() {
        return LabsEntitlementState::NotEntitled {
            reason: "Labs entitlement token missing subject".to_string(),
        };
    }
    if claims.exp <= claims.iat
        || claims.exp.saturating_sub(claims.iat) > MAX_LABS_ENTITLEMENT_TOKEN_TTL_SECS
    {
        return LabsEntitlementState::NotEntitled {
            reason: "Labs entitlement token lifetime is invalid".to_string(),
        };
    }
    if claims.iat > now_unix.saturating_add(LABS_ENTITLEMENT_CLOCK_SKEW_SECS) {
        return LabsEntitlementState::NotEntitled {
            reason: "Labs entitlement token is not yet valid".to_string(),
        };
    }
    if claims.revoked {
        return LabsEntitlementState::Revoked {
            reason: "Waylode Labs account entitlement has been revoked".to_string(),
        };
    }
    if claims.exp <= now_unix {
        return LabsEntitlementState::NotEntitled {
            reason: "Labs entitlement token has expired".to_string(),
        };
    }
    if !claims.labs {
        return LabsEntitlementState::NotEntitled {
            reason: "Current account does not have an active Labs entitlement".to_string(),
        };
    }

    LabsEntitlementState::Entitled {
        subject: Some(claims.sub),
        expires_at_unix: Some(claims.exp),
    }
}

/// Verifies a signed Labs entitlement token against the compiled-in verifying
/// keys at the current wall-clock time.
pub fn verify_labs_entitlement_token(token: &str) -> LabsEntitlementState {
    let keys = compiled_labs_entitlement_verifying_keys();
    verify_labs_entitlement_token_with_keys(token, &keys, now_unix_secs())
}

/// Loads and verifies `~/.config/waylode/labs-entitlement.token` from `dir`
/// using symlink refusal (`O_NOFOLLOW`) and bounded reads.
pub fn load_labs_entitlement_from_dir(
    dir: &Path,
    verifying_keys: &[VerifyingKey],
    now_unix: u64,
) -> LabsEntitlementState {
    let path = dir.join(LABS_ENTITLEMENT_TOKEN_FILE);
    if !path.exists() {
        return LabsEntitlementState::NotEntitled {
            reason: "Labs channels require a verified Waylode Labs account entitlement".to_string(),
        };
    }
    if refuse_if_symlink(&path).is_err() {
        return LabsEntitlementState::NotEntitled {
            reason: "refusing symlinked Labs entitlement token file".to_string(),
        };
    }
    let bytes = match read_regular_file_bytes(&path) {
        Ok(b) if b.len() <= MAX_LABS_ENTITLEMENT_TOKEN_BYTES => b,
        _ => {
            return LabsEntitlementState::NotEntitled {
                reason: "unable to read Labs entitlement token file".to_string(),
            }
        }
    };
    let Ok(raw) = std::str::from_utf8(&bytes) else {
        return LabsEntitlementState::NotEntitled {
            reason: "Labs entitlement token file is not valid UTF-8".to_string(),
        };
    };
    verify_labs_entitlement_token_with_keys(raw, verifying_keys, now_unix)
}

/// Resolves the Labs entitlement state for an OSS Waylode build from either an
/// explicit signed token or `~/.config/waylode/labs-entitlement.token`.
pub fn resolve_oss_labs_entitlement(explicit_token: Option<&str>) -> LabsEntitlementState {
    let keys = compiled_labs_entitlement_verifying_keys();
    let now = now_unix_secs();
    if let Some(token) = explicit_token {
        return verify_labs_entitlement_token_with_keys(token, &keys, now);
    }
    let Some(dir) = default_channel_path()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    else {
        return LabsEntitlementState::NotEntitled {
            reason: "Labs channels require a verified Waylode Labs account entitlement".to_string(),
        };
    };
    load_labs_entitlement_from_dir(&dir, &keys, now)
}

/// Why enterprise `policy.json` forbids updates, or `None` when it does not. A
/// policy that failed validation forbids them. Read before any network request.
pub fn updates_disabled_by_policy(outcome: &PolicyLoadOutcome) -> Option<UpdaterError> {
    match outcome {
        PolicyLoadOutcome::Rejected { reason, .. } => {
            Some(UpdaterError::UpdatesDisabledByPolicy(reason.clone()))
        }
        PolicyLoadOutcome::Loaded { policy, path } if policy.updates_disabled == Some(true) => {
            Some(UpdaterError::UpdatesDisabledByPolicy(format!(
                "updates_disabled is true in '{}'",
                path.display()
            )))
        }
        PolicyLoadOutcome::Loaded { .. } | PolicyLoadOutcome::Absent => None,
    }
}

/// Enforces Labs entitlement gating before fetching, subscribing to, or staging
/// a Labs channel (`labs-stable` or `labs-beta`).
pub fn enforce_channel_entitlement(
    channel: ReleaseChannel,
    entitlement: &LabsEntitlementState,
    now_unix: u64,
) -> Result<(), UpdaterError> {
    if !channel.requires_labs_entitlement() {
        return Ok(());
    }
    if entitlement.is_entitled(now_unix) {
        return Ok(());
    }
    Err(UpdaterError::EntitlementRequired {
        channel,
        reason: entitlement
            .denial_reason(now_unix)
            .unwrap_or_else(|| "verified Labs account entitlement is required".to_string()),
    })
}

/// Reason a cross-track Labs-to-OSS downgrade is explicitly permitted.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DowngradeReason {
    UserConfirmed,
    EntitlementRevoked,
}

/// Track-aware downgrade policy for channel transitions.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum DowngradePolicy {
    /// Block all downgrades (`candidate < current`).
    #[default]
    Disallow,
    /// Permit downgrading strictly when transitioning from `Labs` -> `Oss`.
    /// Same-track downgrades (`Oss -> Oss`, `Labs -> Labs`) remain refused.
    AllowLabsToOss { reason: DowngradeReason },
}

impl DowngradePolicy {
    fn allows(self, current_track: ReleaseTrack, target_track: ReleaseTrack) -> bool {
        matches!(
            (self, current_track, target_track),
            (
                Self::AllowLabsToOss { .. },
                ReleaseTrack::Labs,
                ReleaseTrack::Oss
            )
        )
    }
}

/// Host installation kind governing whether atomic self-swap is supported.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InstallKind {
    MacOsAppBundle,
    WindowsNsis,
    WindowsMsi,
    LinuxAppImage,
    LinuxHeadlessSuite,
    PackageManagedDeb,
    PackageManagedRpm,
    MacOsTranslocated,
    Unknown,
}

impl InstallKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MacOsAppBundle => "macos_app",
            Self::WindowsNsis => "windows_nsis",
            Self::WindowsMsi => "windows_msi",
            Self::LinuxAppImage => "linux_appimage",
            Self::LinuxHeadlessSuite => "linux_headless_suite",
            Self::PackageManagedDeb => "linux_deb",
            Self::PackageManagedRpm => "linux_rpm",
            Self::MacOsTranslocated => "macos_translocated",
            Self::Unknown => "unknown",
        }
    }

    /// Whether an update may be applied in place. Only the headless Linux suite
    /// may: it is a folder of plain binaries. Every other kind is one signed
    /// bundle, installer or package, which its release page updates.
    pub fn supports_self_swap(self) -> bool {
        matches!(self, Self::LinuxHeadlessSuite)
    }

    /// Refuses every kind [`Self::supports_self_swap`] does not name.
    pub fn require_self_swap(self) -> Result<(), UpdaterError> {
        if self.supports_self_swap() {
            Ok(())
        } else {
            Err(UpdaterError::UnsupportedInstallMethod(
                self.as_str().to_string(),
            ))
        }
    }

    pub fn from_install_method(method: &str) -> Self {
        match method {
            "macos_app" => Self::MacOsAppBundle,
            "macos_translocated" => Self::MacOsTranslocated,
            "linux_appimage" => Self::LinuxAppImage,
            "linux_headless_suite" => Self::LinuxHeadlessSuite,
            "linux_deb" => Self::PackageManagedDeb,
            "linux_rpm" => Self::PackageManagedRpm,
            "windows_installer" | "windows_nsis" => Self::WindowsNsis,
            "windows_msi" => Self::WindowsMsi,
            _ => Self::Unknown,
        }
    }
}

/// On-disk JSON record for `~/.config/waylode/channel.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PersistedChannel {
    channel: ReleaseChannel,
}

/// Outcome of one update check, shaped for direct rendering (`camelCase`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheck {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub release_url: String,
    pub checked: bool,
    pub error: Option<String>,
    pub channel: String,
    pub arch: String,
    pub install_method: String,
    pub recommended_asset: Option<String>,
    pub checksums_url: Option<String>,
}

impl UpdateCheck {
    pub fn failed_on(channel: ReleaseChannel, error: String) -> Self {
        Self {
            current_version: CURRENT_VERSION.to_string(),
            latest_version: String::new(),
            update_available: false,
            release_url: format!("{}/releases", REPOSITORY_URL.trim_end_matches(".git")),
            checked: false,
            error: Some(error),
            channel: channel.as_str().to_string(),
            arch: std::env::consts::ARCH.to_string(),
            install_method: detect_install_method().to_string(),
            recommended_asset: None,
            checksums_url: None,
        }
    }
}

/// Maps an HTTP 404 response on a channel manifest to a non-error "no update"
/// outcome, per `docs/RELEASE_CHANNELS.md` (channel files can be briefly absent
/// during atomic asset replacement).
pub fn map_manifest_http_404(channel: ReleaseChannel) -> UpdateCheck {
    UpdateCheck {
        current_version: CURRENT_VERSION.to_string(),
        latest_version: CURRENT_VERSION.to_string(),
        update_available: false,
        release_url: format!("{}/releases", REPOSITORY_URL.trim_end_matches(".git")),
        checked: true,
        error: None,
        channel: channel.as_str().to_string(),
        arch: std::env::consts::ARCH.to_string(),
        install_method: detect_install_method().to_string(),
        recommended_asset: None,
        checksums_url: None,
    }
}

/// Whether an update check was triggered automatically (background) or manually
/// by the user ("Check for updates").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelCheckMode {
    Automatic,
    Manual,
}

/// Platform entry inside a signed channel manifest (`oss-stable.json`,
/// `oss-beta.json`, `labs-stable.json`, `labs-beta.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlatformTarget {
    pub url: String,
    pub signature: String,
}

/// Compatibility alias for [`PlatformTarget`].
pub type ChannelPlatformEntry = PlatformTarget;

/// Staged rollout percentage carried in `waylode.rollout`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RolloutConfig {
    pub percent: u8,
}

/// Compatibility alias for [`RolloutConfig`].
pub type WaylodeRollout = RolloutConfig;

/// Waylode extension block embedded inside each channel manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaylodeManifestBlock {
    pub schema: u32,
    pub channel: String,
    pub halted: bool,
    #[serde(default)]
    pub halt_reason: String,
    pub rollout: RolloutConfig,
    pub notes_url: String,
    /// Base64-encoded JSON of [`SignedUpdateMeta`].
    pub meta: String,
    /// Base64-encoded minisign signature box over the decoded `meta` bytes.
    pub meta_sig: String,
}

/// Compatibility alias for [`WaylodeManifestBlock`].
pub type WaylodeExtension = WaylodeManifestBlock;

/// Four-channel signed manifest served from the rolling `update-channels`
/// release (or an enterprise `custom_update_base_url` mirror).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelManifest {
    pub version: String,
    pub notes: String,
    pub pub_date: String,
    pub platforms: BTreeMap<String, PlatformTarget>,
    pub waylode: WaylodeManifestBlock,
}

/// Per-platform file name and SHA-256 hash pinned inside [`SignedUpdateMeta`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedPlatformHash {
    pub file: String,
    pub sha256: String,
}

/// Compatibility alias for [`SignedPlatformHash`].
pub type SignedMetaPlatform = SignedPlatformHash;

/// Signed metadata committed inside `waylode.meta` and authenticated by
/// `waylode.meta_sig`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedUpdateMeta {
    pub schema: u32,
    pub version: String,
    pub channels: Vec<String>,
    #[serde(default)]
    pub min_supported: Option<String>,
    #[serde(default)]
    pub critical: bool,
    pub notes_sha256: String,
    /// Release-notes URL bound inside the signed metadata. Optional during
    /// staged migration of legacy `schema: 1` manifests; when present it must
    /// exactly equal `waylode.notes_url` and pass the release-notes allowlist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes_url: Option<String>,
    pub platforms: BTreeMap<String, SignedPlatformHash>,
}

/// Result of verifying and evaluating a signed channel manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelUpdateDecision {
    pub offer_update: bool,
    pub is_newer: bool,
    pub is_downgrade: bool,
    pub halted: bool,
    pub halt_reason: String,
    pub rollout_percent: u8,
    pub rollout_bucket: u8,
    pub critical: bool,
    pub min_supported: Option<String>,
    pub notes: String,
    pub notes_url: String,
    pub installer_file: String,
    pub validated: ValidatedUpdate,
    /// Verified target materialized from the signed manifest when `offer_update`
    /// is true. Stored inside the Rust updater session state machine so frontend
    /// IPC callers never pass download URLs, digests, or signatures back to Rust.
    pub verified_target: Option<VerifiedUpdaterTarget>,
}

/// Tauri event emitted whenever the Rust updater session state machine changes
/// phase (check, stage, readiness, apply, rollback, or channel change).
pub const UPDATER_STATUS_EVENT: &str = "updater-status-changed";

/// Lifecycle phase of the in-app Rust updater state machine.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdaterSessionPhase {
    #[default]
    Idle,
    Checking,
    UpdateAvailable,
    UpToDate,
    Staging,
    Staged,
    Applying,
    Applied,
    RollingBack,
    RolledBack,
    Error,
}

/// Snapshot emitted over Tauri event [`UPDATER_STATUS_EVENT`] to keep Settings
/// and menu UI synchronized without exposing raw download URLs or signatures for
/// round-tripping.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdaterStatusEvent {
    pub phase: UpdaterSessionPhase,
    pub channel: ReleaseChannel,
    pub latest_version: Option<String>,
    pub staged_version: Option<String>,
    pub ready_to_restart: Option<bool>,
    pub defer_reasons: Vec<String>,
    pub message: Option<String>,
    pub is_downgrade: bool,
}

#[derive(Debug, Default)]
struct UpdaterSessionInner {
    phase: UpdaterSessionPhase,
    last_verified_target: Option<VerifiedUpdaterTarget>,
    last_verified_is_downgrade: bool,
    last_staged_version: Option<String>,
    last_status_event: Option<UpdaterStatusEvent>,
}

/// Status message for a Labs-to-OSS downgrade that a check found but nobody
/// confirmed: the check only notifies and nothing is cached for staging.
pub const UNCONFIRMED_DOWNGRADE_NOTICE: &str =
    "Moving this install from Labs to the open-source build needs your confirmation; \
     an update check only notifies";

/// Status message for an offered update that the app cannot stage: a headless
/// suite install, whose archive is pinned by `suite-lock.json`.
pub const CLI_ONLY_UPDATE_NOTICE: &str = "Apply this update with `wl update apply`";

/// Thread-safe Rust-owned updater session state machine.
///
/// Owns the last cryptographically verified [`VerifiedUpdaterTarget`] so
/// `cmd_updater_download_and_stage` and `cmd_updater_apply` never trust target
/// URLs, digests, or signatures supplied by frontend IPC arguments.
#[derive(Debug, Default)]
pub struct UpdaterSessionState {
    inner: std::sync::Mutex<UpdaterSessionInner>,
}

impl UpdaterSessionState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records an update check. A Labs-to-OSS downgrade target is cached for
    /// staging only when `downgrade_confirmed` (a manual check the person
    /// confirmed); otherwise the check only notifies, and any target cached by
    /// an earlier check is dropped so nothing stale can be staged in its place.
    pub fn record_check_result(
        &self,
        channel: ReleaseChannel,
        check: &UpdateCheck,
        verified_target: Option<VerifiedUpdaterTarget>,
        is_downgrade: bool,
        downgrade_confirmed: bool,
    ) -> UpdaterStatusEvent {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let phase = if !check.checked {
            UpdaterSessionPhase::Error
        } else if check.update_available {
            UpdaterSessionPhase::UpdateAvailable
        } else {
            UpdaterSessionPhase::UpToDate
        };
        inner.phase = phase;
        let mut message = check.error.clone();
        let mut notify_only_downgrade = false;
        if let Some(target) = verified_target {
            if is_downgrade && !downgrade_confirmed {
                inner.last_verified_target = None;
                inner.last_verified_is_downgrade = false;
                notify_only_downgrade = true;
                message.get_or_insert_with(|| UNCONFIRMED_DOWNGRADE_NOTICE.to_string());
            } else {
                inner.last_verified_target = Some(target);
                inner.last_verified_is_downgrade = is_downgrade;
            }
        } else if check.checked {
            inner.last_verified_target = None;
            inner.last_verified_is_downgrade = false;
            if check.update_available {
                message.get_or_insert_with(|| CLI_ONLY_UPDATE_NOTICE.to_string());
            }
        }
        let event = UpdaterStatusEvent {
            phase,
            channel,
            latest_version: (!check.latest_version.is_empty())
                .then(|| check.latest_version.clone()),
            staged_version: inner.last_staged_version.clone(),
            ready_to_restart: None,
            defer_reasons: Vec::new(),
            message,
            is_downgrade: notify_only_downgrade || inner.last_verified_is_downgrade,
        };
        inner.last_status_event = Some(event.clone());
        event
    }

    pub fn cached_verified_target(&self) -> Option<(VerifiedUpdaterTarget, bool)> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner
            .last_verified_target
            .clone()
            .map(|t| (t, inner.last_verified_is_downgrade))
    }

    pub fn transition(
        &self,
        phase: UpdaterSessionPhase,
        channel: ReleaseChannel,
        staged_version: Option<String>,
        ready_to_restart: Option<bool>,
        defer_reasons: Vec<String>,
        message: Option<String>,
    ) -> UpdaterStatusEvent {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.phase = phase;
        if let Some(ref staged) = staged_version {
            inner.last_staged_version = Some(staged.clone());
        } else if matches!(
            phase,
            UpdaterSessionPhase::Applied | UpdaterSessionPhase::RolledBack
        ) {
            inner.last_staged_version = None;
            inner.last_verified_target = None;
            inner.last_verified_is_downgrade = false;
        }
        let event = UpdaterStatusEvent {
            phase,
            channel,
            latest_version: inner
                .last_verified_target
                .as_ref()
                .map(|t| t.version.clone()),
            staged_version: inner.last_staged_version.clone(),
            ready_to_restart,
            defer_reasons,
            message,
            is_downgrade: inner.last_verified_is_downgrade,
        };
        inner.last_status_event = Some(event.clone());
        event
    }

    pub fn clear_for_channel_change(&self, channel: ReleaseChannel) -> UpdaterStatusEvent {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.phase = UpdaterSessionPhase::Idle;
        inner.last_verified_target = None;
        inner.last_verified_is_downgrade = false;
        let event = UpdaterStatusEvent {
            phase: UpdaterSessionPhase::Idle,
            channel,
            latest_version: None,
            staged_version: inner.last_staged_version.clone(),
            ready_to_restart: None,
            defer_reasons: Vec::new(),
            message: Some(format!("Switched channel to {}", channel.as_str())),
            is_downgrade: false,
        };
        inner.last_status_event = Some(event.clone());
        event
    }

    pub fn last_status(&self) -> Option<UpdaterStatusEvent> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.last_status_event.clone()
    }

    #[cfg(test)]
    pub fn reset(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *inner = UpdaterSessionInner::default();
    }
}

/// Legacy single-platform signed update manifest (retained for direct Ed25519 tests).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateManifest {
    pub version: String,
    pub channel: ReleaseChannel,
    pub sha256: String,
    pub signature: String,
    pub url: String,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub notes_url: Option<String>,
    #[serde(default)]
    pub pub_date: Option<String>,
}

/// Verified update ready for staging and readiness gating.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ValidatedUpdate {
    pub version: String,
    pub channel: ReleaseChannel,
    pub sha256: String,
    pub url: String,
    pub signature_verified: bool,
}

/// Active workspace workload snapshot consulted before prompting for restart.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BusyWorkloadSnapshot {
    pub active_build_leases: usize,
    pub active_agent_runs: usize,
    pub active_git_mutations: usize,
    pub ptyd_preserved_terminals: usize,
}

/// Busy-gated update restart decision.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateReadiness {
    pub version: String,
    pub channel: ReleaseChannel,
    pub ready_to_restart: bool,
    pub status: String,
    pub defer_reasons: Vec<String>,
    pub terminals_preserved_by_ptyd: bool,
    pub ptyd_note: String,
}

/// IPC-friendly status snapshot for Settings / CLI queries.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdaterChannelStatus {
    pub current_version: String,
    pub channel: ReleaseChannel,
    pub track: ReleaseTrack,
    pub config_path: String,
    pub ptyd_preserves_terminals: bool,
    pub install_kind: InstallKind,
    pub self_swap_supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_version: Option<String>,
    /// True when `swap-state.json` records a `"verified"` swap whose backup
    /// still exists on disk and can be rolled back.
    #[serde(default)]
    pub rollback_available: bool,
    /// Previous version that `rollback_last_swap` would restore when
    /// `rollback_available` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_version: Option<String>,
}

/// Metadata persisted for a verified, privately staged update payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StagedUpdate {
    pub version: String,
    pub channel: ReleaseChannel,
    pub platform: String,
    pub file_name: String,
    pub sha256: String,
    pub signature: String,
    pub staged_path: PathBuf,
    pub size_bytes: u64,
    pub staged_at_unix: u64,
    pub is_downgrade: bool,
}

/// Windows NSIS / MSI Authenticode and elevation metadata captured during swap.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WindowsInstallerMetadata {
    pub installer_type: String,
    pub elevation_required: bool,
    pub authenticode_expected_subject: String,
    pub silent_args: Vec<String>,
}

/// Per-binary swap record for multi-binary `LinuxHeadlessSuite` updates so
/// automatic and manual rollback can restore every prior binary cleanly.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SuiteSwappedBinary {
    pub name: String,
    pub had_previous: bool,
}

/// Journal entry persisted in `swap-state.json` to coordinate atomic swap and
/// deterministic rollback on launch failure.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SwapJournal {
    pub schema_version: u32,
    pub version: String,
    pub previous_version: String,
    pub channel: ReleaseChannel,
    pub install_kind: InstallKind,
    pub install_target: PathBuf,
    pub backup_path: PathBuf,
    pub staged_path: PathBuf,
    pub state: String,
    pub gatekeeper_preserved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_metadata: Option<WindowsInstallerMetadata>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suite_binaries: Vec<SuiteSwappedBinary>,
    pub updated_at_unix: u64,
}

/// Result of applying a staged update via platform atomic swap.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApplySwapOutcome {
    pub applied: bool,
    pub rolled_back: bool,
    pub version: String,
    pub previous_version: String,
    pub channel: ReleaseChannel,
    pub install_kind: InstallKind,
    pub install_target: String,
    pub backup_path: String,
    pub gatekeeper_preserved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_metadata: Option<WindowsInstallerMetadata>,
    pub ptyd_preserves_terminals: bool,
    /// The credential broker's pin manifest names the new binaries now. A broker
    /// that was started with it reads it only once, and refuses them until it is
    /// restarted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub broker_pins_updated: bool,
}

/// Result of rolling back a swapped installation from its backup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RollbackOutcome {
    pub restored: bool,
    pub restored_version: String,
    pub install_target: String,
    pub backup_path: String,
}

/// Errors produced by channel persistence, manifest verification, staging, or atomic swap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdaterError {
    InvalidChannel(String),
    ConfigIo(String),
    InvalidManifestJson(String),
    InvalidVersion(String),
    DowngradeRefused {
        current: String,
        candidate: String,
    },
    ChannelMismatch {
        subscribed: ReleaseChannel,
        manifest: ReleaseChannel,
    },
    EntitlementRequired {
        channel: ReleaseChannel,
        reason: String,
    },
    InvalidSha256(String),
    InsecureUrl(String),
    InvalidSignature(String),
    UpdatesDisabledByPolicy(String),
    ChannelLockedByPolicy {
        pinned: ReleaseChannel,
        reason: String,
    },
    CustomUpdateUrlMismatch {
        expected_base: String,
        actual: String,
    },
    MissingPlatform(String),
    InsufficientDiskSpace {
        required: u64,
        available: u64,
    },
    PayloadTooLarge {
        size: u64,
        max: u64,
    },
    PayloadDigestMismatch {
        expected: String,
        actual: String,
    },
    SymlinkRefused(String),
    UnsupportedInstallMethod(String),
    DeferredBusy(Vec<String>),
    Network(String),
    StagingIo(String),
    SwapRolledBack {
        reason: String,
        rollback_succeeded: bool,
    },
    SwapIo(String),
}

impl fmt::Display for UpdaterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidChannel(raw) => {
                write!(
                    f,
                    "invalid release channel '{raw}' (expected oss-stable, oss-beta, labs-stable, or labs-beta)"
                )
            }
            Self::ConfigIo(msg) => write!(f, "release channel storage error: {msg}"),
            Self::InvalidManifestJson(msg) => write!(f, "malformed update manifest JSON: {msg}"),
            Self::InvalidVersion(ver) => write!(f, "invalid semver version '{ver}'"),
            Self::DowngradeRefused { current, candidate } => {
                write!(f, "refusing downgrade from {current} to {candidate}")
            }
            Self::ChannelMismatch {
                subscribed,
                manifest,
            } => write!(
                f,
                "manifest channel '{manifest}' is not eligible for subscribed channel '{subscribed}'"
            ),
            Self::EntitlementRequired { channel, reason } => write!(
                f,
                "channel '{channel}' requires a verified Labs entitlement: {reason}"
            ),
            Self::InvalidSha256(hex) => {
                write!(f, "invalid SHA-256 digest '{hex}' (expected 64 hex chars)")
            }
            Self::InsecureUrl(msg) => write!(f, "update URL rejected: {msg}"),
            Self::InvalidSignature(msg) => write!(f, "update signature verification failed: {msg}"),
            Self::UpdatesDisabledByPolicy(reason) => {
                write!(f, "updates are disabled by enterprise policy: {reason}")
            }
            Self::ChannelLockedByPolicy { pinned, reason } => write!(
                f,
                "release channel is locked to '{pinned}' by enterprise policy: {reason}"
            ),
            Self::CustomUpdateUrlMismatch {
                expected_base,
                actual,
            } => write!(
                f,
                "update URL '{actual}' does not match enterprise custom_update_base_url '{expected_base}'"
            ),
            Self::MissingPlatform(target) => {
                write!(f, "update manifest has no entry for platform '{target}'")
            }
            Self::InsufficientDiskSpace {
                required,
                available,
            } => write!(
                f,
                "insufficient disk space for update staging: required {required} bytes, available {available} bytes"
            ),
            Self::PayloadTooLarge { size, max } => write!(
                f,
                "update payload size {size} bytes exceeds maximum allowed {max} bytes"
            ),
            Self::PayloadDigestMismatch { expected, actual } => write!(
                f,
                "update payload SHA-256 mismatch: expected {expected}, got {actual}"
            ),
            Self::SymlinkRefused(path) => {
                write!(f, "refusing symlink path '{path}' (O_NOFOLLOW)")
            }
            Self::UnsupportedInstallMethod(method) => write!(
                f,
                "Waylode does not update this installation ('{method}') in place; install the new version from its release page or your package manager"
            ),
            Self::DeferredBusy(reasons) => write!(
                f,
                "update restart deferred while workspace is busy: {}",
                reasons.join(", ")
            ),
            Self::Network(msg) => write!(f, "updater network error: {msg}"),
            Self::StagingIo(msg) => write!(f, "updater staging error: {msg}"),
            Self::SwapRolledBack {
                reason,
                rollback_succeeded,
            } => write!(
                f,
                "update launch verification failed ({reason}); rollback_succeeded={rollback_succeeded}"
            ),
            Self::SwapIo(msg) => write!(f, "updater atomic swap error: {msg}"),
        }
    }
}

impl std::error::Error for UpdaterError {}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

// ---------------------------------------------------------------------------
// Private file I/O helpers (0700 dirs, 0600 files, O_NOFOLLOW symlink refusal)
// ---------------------------------------------------------------------------

fn refuse_if_symlink(path: &Path) -> Result<bool, UpdaterError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(UpdaterError::SymlinkRefused(path.display().to_string()));
            }
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(UpdaterError::ConfigIo(format!(
            "failed to stat '{}': {err}",
            path.display()
        ))),
    }
}

fn read_regular_file_bytes(path: &Path) -> Result<Vec<u8>, UpdaterError> {
    refuse_if_symlink(path)?;
    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|e| {
                if e.raw_os_error() == Some(libc::ELOOP) {
                    UpdaterError::SymlinkRefused(path.display().to_string())
                } else {
                    UpdaterError::ConfigIo(format!("failed to open '{}': {e}", path.display()))
                }
            })?
    };
    #[cfg(not(unix))]
    let mut file = std::fs::File::open(path)
        .map_err(|e| UpdaterError::ConfigIo(format!("failed to open '{}': {e}", path.display())))?;

    let meta = file
        .metadata()
        .map_err(|e| UpdaterError::ConfigIo(format!("failed to stat '{}': {e}", path.display())))?;
    if !meta.file_type().is_file() {
        return Err(UpdaterError::ConfigIo(format!(
            "'{}' is not a regular file",
            path.display()
        )));
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)
        .map_err(|e| UpdaterError::ConfigIo(format!("failed to read '{}': {e}", path.display())))?;
    Ok(buf)
}

fn read_regular_file_string(path: &Path) -> Result<String, UpdaterError> {
    let bytes = read_regular_file_bytes(path)?;
    String::from_utf8(bytes)
        .map_err(|e| UpdaterError::ConfigIo(format!("invalid UTF-8 in '{}': {e}", path.display())))
}

fn write_private_atomic(path: &Path, data: &[u8]) -> Result<(), UpdaterError> {
    refuse_if_symlink(path)?;
    let parent = path.parent().ok_or_else(|| {
        UpdaterError::ConfigIo(format!("path '{}' has no parent directory", path.display()))
    })?;
    ensure_private_dir(parent)?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("updater");
    let nonce = format!(
        "{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        data.len()
    );
    let tmp_path = parent.join(format!(".{file_name}.{nonce}.tmp"));
    refuse_if_symlink(&tmp_path)?;

    let mut file = {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        opts.open(&tmp_path).map_err(|e| {
            UpdaterError::ConfigIo(format!("failed to create '{}': {e}", tmp_path.display()))
        })?
    };

    if let Err(err) = file.write_all(data).and_then(|()| file.sync_all()) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(UpdaterError::ConfigIo(format!(
            "failed to write '{}': {err}",
            tmp_path.display()
        )));
    }
    drop(file);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600)).map_err(
            |e| {
                let _ = std::fs::remove_file(&tmp_path);
                UpdaterError::ConfigIo(format!(
                    "failed to chmod 0600 '{}': {e}",
                    tmp_path.display()
                ))
            },
        )?;
    }

    // Re-check target right before rename to narrow symlink race window.
    refuse_if_symlink(path)?;
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(UpdaterError::ConfigIo(format!(
            "failed to rename '{}' -> '{}': {err}",
            tmp_path.display(),
            path.display()
        )));
    }
    Ok(())
}

fn ensure_private_dir(dir: &Path) -> Result<(), UpdaterError> {
    if refuse_if_symlink(dir)? {
        let meta = std::fs::symlink_metadata(dir).map_err(|e| {
            UpdaterError::StagingIo(format!("failed to stat '{}': {e}", dir.display()))
        })?;
        if !meta.file_type().is_dir() {
            return Err(UpdaterError::StagingIo(format!(
                "'{}' exists and is not a directory",
                dir.display()
            )));
        }
    } else {
        std::fs::create_dir_all(dir).map_err(|e| {
            UpdaterError::StagingIo(format!("failed to create '{}': {e}", dir.display()))
        })?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| {
            UpdaterError::StagingIo(format!("failed to chmod 0700 '{}': {e}", dir.display()))
        })?;
    }
    Ok(())
}

/// Ensures the private staging directory exists with `0700` permissions and
/// refuses symlinks.
pub fn ensure_private_staging_dir(dir: &Path) -> Result<(), UpdaterError> {
    ensure_private_dir(dir)
}

/// Default path for persisted update channel (`~/.config/waylode/channel.json`).
pub fn default_channel_path() -> Result<PathBuf, UpdaterError> {
    crate::path_layout::config_dir()
        .map(|dir| dir.join("channel.json"))
        .ok_or_else(|| UpdaterError::ConfigIo("cannot resolve user config directory".to_string()))
}

/// Default private staging directory (`~/.config/waylode/updater-staging`, `0700`).
pub fn default_staging_dir() -> Result<PathBuf, UpdaterError> {
    crate::path_layout::config_dir()
        .map(|dir| dir.join("updater-staging"))
        .ok_or_else(|| UpdaterError::StagingIo("cannot resolve user config directory".to_string()))
}

/// Reads the persisted update channel from `path`, defaulting to `OssStable`
/// when absent. Legacy `"preview"` normalizes to `LabsStable`. Refuses symlinks
/// via `O_NOFOLLOW`.
pub fn load_channel_from(path: &Path) -> Result<ReleaseChannel, UpdaterError> {
    if !path.exists() && std::fs::symlink_metadata(path).is_err() {
        return Ok(ReleaseChannel::OssStable);
    }
    let raw = read_regular_file_string(path)?;
    // `install.ps1` writes this file, and Windows PowerShell 5.1 puts a byte-order
    // mark in front of UTF-8. It is not whitespace, so `trim` leaves it, and a
    // refused file reads as the stable channel to someone who chose the beta.
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw).trim();
    if trimmed.is_empty() {
        return Ok(ReleaseChannel::OssStable);
    }
    if let Ok(parsed) = serde_json::from_str::<PersistedChannel>(trimmed) {
        return Ok(parsed.channel);
    }
    ReleaseChannel::parse(trimmed)
}

/// Persists `channel` atomically to `path` with `0600` mode and `O_NOFOLLOW`.
pub fn save_channel_to(path: &Path, channel: ReleaseChannel) -> Result<(), UpdaterError> {
    let payload = serde_json::to_string_pretty(&PersistedChannel { channel })
        .map_err(|e| UpdaterError::ConfigIo(e.to_string()))?;
    write_private_atomic(path, format!("{payload}\n").as_bytes())
}

/// Loads the active channel, checking enterprise `policy.json` before reading
/// `channel.json` at `path`. Fails closed if `policy.json` is rejected.
pub fn load_channel_with_policy(
    path: &Path,
    outcome: &PolicyLoadOutcome,
) -> Result<ReleaseChannel, UpdaterError> {
    match outcome {
        PolicyLoadOutcome::Rejected { reason, .. } => {
            Err(UpdaterError::UpdatesDisabledByPolicy(reason.clone()))
        }
        PolicyLoadOutcome::Loaded { policy, .. } => {
            if let Some(ref pinned) = policy.pinned_channel {
                return ReleaseChannel::parse(pinned);
            }
            load_channel_from(path)
        }
        PolicyLoadOutcome::Absent => load_channel_from(path),
    }
}

/// Persists `channel` to `path`, rejecting changes when enterprise `policy.json`
/// locks the channel, disables updates, or fails security validation.
pub fn save_channel_with_policy(
    path: &Path,
    channel: ReleaseChannel,
    outcome: &PolicyLoadOutcome,
) -> Result<(), UpdaterError> {
    match outcome {
        PolicyLoadOutcome::Rejected { reason, .. } => Err(UpdaterError::ChannelLockedByPolicy {
            pinned: ReleaseChannel::OssStable,
            reason: format!("enterprise policy failed validation (failing closed): {reason}"),
        }),
        PolicyLoadOutcome::Loaded {
            policy,
            path: policy_path,
        } => {
            if policy.updates_disabled == Some(true) {
                return Err(UpdaterError::UpdatesDisabledByPolicy(format!(
                    "updates_disabled is true in '{}'",
                    policy_path.display()
                )));
            }
            if let Some(ref pinned_raw) = policy.pinned_channel {
                let pinned = ReleaseChannel::parse(pinned_raw)?;
                if channel == pinned {
                    return Ok(());
                }
                return Err(UpdaterError::ChannelLockedByPolicy {
                    pinned,
                    reason: format!("pinned_channel is set in '{}'", policy_path.display()),
                });
            }
            save_channel_to(path, channel)
        }
        PolicyLoadOutcome::Absent => save_channel_to(path, channel),
    }
}

/// Persists `channel` to `path` after enforcing BOTH enterprise policy and
/// verified Labs entitlement gating for `labs-stable` / `labs-beta`.
pub fn set_channel_with_policy_and_entitlement(
    path: &Path,
    channel: ReleaseChannel,
    outcome: &PolicyLoadOutcome,
    entitlement: &LabsEntitlementState,
) -> Result<(), UpdaterError> {
    enforce_channel_entitlement(channel, entitlement, now_unix_secs())?;
    save_channel_with_policy(path, channel, outcome)
}

/// Loads the active channel from the default config directory, checking
/// enterprise `policy.json` first.
pub fn load_channel() -> Result<ReleaseChannel, UpdaterError> {
    let path = default_channel_path()?;
    load_channel_with_policy(&path, &load_enterprise_policy())
}

/// Persists the active channel to the default config directory, rejecting
/// changes when locked by enterprise `policy.json`.
pub fn save_channel(channel: ReleaseChannel) -> Result<(), UpdaterError> {
    let path = default_channel_path()?;
    save_channel_with_policy(&path, channel, &load_enterprise_policy())
}

/// Returns `(rollback_available, rollback_version)` for `staging_dir`.
///
/// Fails closed: missing, malformed, or already `rolled_back` swap journals, as
/// well as journals whose `backup_path` no longer exists on disk, report
/// `(false, None)`.
pub fn rollback_availability(staging_dir: &Path) -> (bool, Option<String>) {
    let Some(journal) = load_swap_journal(staging_dir).ok().flatten() else {
        return (false, None);
    };
    if journal.state == "verified" && journal.backup_path.exists() {
        let version =
            (!journal.previous_version.trim().is_empty()).then_some(journal.previous_version);
        (true, version)
    } else {
        (false, None)
    }
}

/// Computes a channel status snapshot against explicit paths and policy so
/// `channel_status()` and hermetic unit tests share identical logic.
fn channel_status_in(
    channel_path: &Path,
    staging_dir: Option<&Path>,
    policy: &PolicyLoadOutcome,
) -> Result<UpdaterChannelStatus, UpdaterError> {
    let channel = load_channel_with_policy(channel_path, policy)?;
    let install_kind = InstallKind::from_install_method(detect_install_method());
    let staged_version = staging_dir
        .and_then(|dir| load_staged_update(dir).ok().flatten())
        .map(|s| s.version);
    let (rollback_available, rollback_version) = staging_dir
        .map(rollback_availability)
        .unwrap_or((false, None));
    Ok(UpdaterChannelStatus {
        current_version: CURRENT_VERSION.to_string(),
        channel,
        track: channel.track(),
        config_path: channel_path.to_string_lossy().into_owned(),
        ptyd_preserves_terminals: true,
        install_kind,
        self_swap_supported: install_kind.supports_self_swap(),
        staged_version,
        rollback_available,
        rollback_version,
    })
}

/// Returns the current channel status snapshot for UI/IPC, consulting
/// enterprise `policy.json` before `channel.json`.
pub fn channel_status() -> Result<UpdaterChannelStatus, UpdaterError> {
    let path = default_channel_path()?;
    let staging_dir = default_staging_dir().ok();
    channel_status_in(&path, staging_dir.as_deref(), &load_enterprise_policy())
}

/// Deterministic local rollout bucket in `0..100`: `sha256(install_id || version) % 100`.
/// The local install ID is never transmitted over the network.
pub fn rollout_bucket(install_id: &str, version: &str) -> u8 {
    let mut hasher = Sha256::new();
    hasher.update(install_id.as_bytes());
    hasher.update(version.as_bytes());
    let digest = hasher.finalize();
    let head = u64::from_be_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ]);
    (head % 100) as u8
}

/// Reads or generates the local random install ID in `~/.config/waylode/install-id`
/// with `0600` permissions. Never leaves the local machine.
pub fn local_install_id() -> String {
    let Some(dir) = crate::path_layout::config_dir() else {
        return "ephemeral-local-install".to_string();
    };
    let path = dir.join("install-id");
    if let Ok(existing) = read_regular_file_string(&path) {
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let seed = format!(
        "{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        path.display()
    );
    let generated = sha256_hex(seed.as_bytes());
    let _ = write_private_atomic(&path, format!("{generated}\n").as_bytes());
    generated
}

/// Rejects synthetic placeholder minisign public keys (`WAYLODE1`).
pub fn assert_not_placeholder_pubkey(pubkey_b64: &str) -> Result<(), UpdaterError> {
    let (key_id, _) = parse_minisign_pubkey(pubkey_b64)?;
    if key_id == PLACEHOLDER_KEY_ID_BE || key_id == PLACEHOLDER_KEY_ID_LE {
        return Err(UpdaterError::InvalidSignature(
            "synthetic placeholder updater public key (WAYLODE1) is forbidden in production"
                .to_string(),
        ));
    }
    Ok(())
}

/// Reads the compiled-in `plugins.updater.pubkey` from `src-tauri/tauri.conf.json`
/// and verifies it is a valid non-placeholder production Ed25519 minisign key.
pub fn compiled_updater_pubkey() -> Result<String, UpdaterError> {
    Ok(compiled_updater_keyring()?.active)
}

/// Reads the compiled-in production minisign keyring (`plugins.updater.pubkey`
/// and optional `plugins.updater.nextPubkey`) from `src-tauri/tauri.conf.json`,
/// rejecting synthetic placeholder keys (`WAYLODE1`) in both slots.
pub fn compiled_updater_keyring() -> Result<UpdaterKeyring, UpdaterError> {
    let conf: serde_json::Value = serde_json::from_str(include_str!("../../tauri.conf.json"))
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid tauri.conf.json: {e}")))?;
    let pubkey = conf
        .pointer("/plugins/updater/pubkey")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            UpdaterError::InvalidSignature(
                "plugins.updater.pubkey missing from tauri.conf.json".to_string(),
            )
        })?;
    let next_pubkey = conf
        .pointer("/plugins/updater/nextPubkey")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| EMBEDDED_UPDATER_NEXT_PUBKEY.map(str::to_string));
    UpdaterKeyring::new(pubkey, next_pubkey)
}

/// Reads the canonical HTTPS channel manifest endpoints from
/// `src-tauri/tauri.conf.json` (`plugins.updater.endpoints`) and validates that
/// every endpoint uses HTTPS.
pub fn compiled_updater_endpoints() -> Result<Vec<String>, UpdaterError> {
    let conf: serde_json::Value = serde_json::from_str(include_str!("../../tauri.conf.json"))
        .map_err(|e| UpdaterError::InvalidManifestJson(format!("invalid tauri.conf.json: {e}")))?;
    let endpoints = conf
        .pointer("/plugins/updater/endpoints")
        .and_then(|v| v.as_array())
        .ok_or_else(|| {
            UpdaterError::InvalidManifestJson(
                "plugins.updater.endpoints missing from tauri.conf.json".to_string(),
            )
        })?;
    if endpoints.is_empty() {
        return Err(UpdaterError::InvalidManifestJson(
            "plugins.updater.endpoints must not be empty".to_string(),
        ));
    }
    let mut validated = Vec::with_capacity(endpoints.len());
    for entry in endpoints {
        let raw = entry.as_str().ok_or_else(|| {
            UpdaterError::InvalidManifestJson(
                "plugins.updater.endpoints must contain only strings".to_string(),
            )
        })?;
        validated.push(validate_https_url(raw)?);
    }
    Ok(validated)
}

/// Parses a base64-encoded minisign public key (`plugins.updater.pubkey`) into
/// `(key_id, ed25519_verifying_key_bytes)`.
pub fn parse_minisign_pubkey(pubkey_b64: &str) -> Result<([u8; 8], [u8; 32]), UpdaterError> {
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(pubkey_b64.trim())
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid base64 pubkey: {e}")))?;
    let text = std::str::from_utf8(&decoded)
        .map_err(|_| UpdaterError::InvalidSignature("pubkey is not UTF-8".to_string()))?;
    let body_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("untrusted comment:"))
        .ok_or_else(|| UpdaterError::InvalidSignature("pubkey missing body line".to_string()))?;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(body_line)
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid base64 pubkey body: {e}")))?;
    if raw.len() != 42 || &raw[0..2] != b"Ed" {
        return Err(UpdaterError::InvalidSignature(
            "pubkey is not a minisign Ed25519 public key".to_string(),
        ));
    }
    let mut key_id = [0u8; 8];
    key_id.copy_from_slice(&raw[2..10]);
    let mut key_bytes = [0u8; 32];
    key_bytes.copy_from_slice(&raw[10..42]);
    Ok((key_id, key_bytes))
}

/// Verifies a base64-encoded minisign signature box (`Ed` or `ED` BLAKE2b-512
/// prehashed), checking key ID, `file:<expected_file>`, `version:<expected_version>`,
/// optional payload bytes, and the global signature over `signature || trusted_comment`.
pub fn verify_minisign_signature_box(
    sig_b64: &str,
    payload: Option<&[u8]>,
    expected_file: &str,
    expected_version: &str,
    expected_key_id: &[u8; 8],
    verifying_key_bytes: &[u8; 32],
) -> Result<(), UpdaterError> {
    let key = VerifyingKey::from_bytes(verifying_key_bytes)
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid verifying key: {e}")))?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(sig_b64.trim())
        .map_err(|e| {
            UpdaterError::InvalidSignature(format!("invalid base64 signature box: {e}"))
        })?;
    let text = std::str::from_utf8(&decoded)
        .map_err(|_| UpdaterError::InvalidSignature("signature box is not UTF-8".to_string()))?;
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() < 4
        || !lines[0].starts_with("untrusted comment:")
        || !lines[2].starts_with("trusted comment: ")
    {
        return Err(UpdaterError::InvalidSignature(
            "malformed minisign signature box".to_string(),
        ));
    }
    let body = base64::engine::general_purpose::STANDARD
        .decode(lines[1].trim())
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid signature body: {e}")))?;
    let global_bytes = base64::engine::general_purpose::STANDARD
        .decode(lines[3].trim())
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid global signature: {e}")))?;
    if body.len() != 74 || global_bytes.len() != 64 {
        return Err(UpdaterError::InvalidSignature(
            "unexpected minisign signature lengths".to_string(),
        ));
    }
    let alg = &body[0..2];
    if alg != b"Ed" && alg != b"ED" {
        return Err(UpdaterError::InvalidSignature(
            "unsupported minisign signature algorithm".to_string(),
        ));
    }
    if &body[2..10] != expected_key_id {
        return Err(UpdaterError::InvalidSignature(
            "signature key ID does not match configured updater public key".to_string(),
        ));
    }
    let trusted = &lines[2]["trusted comment: ".len()..];
    let fields: Vec<&str> = trusted.split('\t').collect();
    let wanted_file = format!("file:{expected_file}");
    let wanted_version = format!("version:{expected_version}");
    if !fields.iter().any(|f| *f == wanted_file) {
        return Err(UpdaterError::InvalidSignature(format!(
            "trusted comment missing {wanted_file}"
        )));
    }
    if !fields.iter().any(|f| *f == wanted_version) {
        return Err(UpdaterError::InvalidSignature(format!(
            "trusted comment missing {wanted_version}"
        )));
    }
    let sig_array: [u8; 64] = body[10..74]
        .try_into()
        .map_err(|_| UpdaterError::InvalidSignature("invalid signature slice".to_string()))?;
    let global_array: [u8; 64] = global_bytes.try_into().map_err(|_| {
        UpdaterError::InvalidSignature("invalid global signature slice".to_string())
    })?;
    let sig = Signature::from_bytes(&sig_array);
    let global_sig = Signature::from_bytes(&global_array);

    if let Some(bytes) = payload {
        if alg == b"ED" {
            let digest = blake2b_512(bytes);
            key.verify(&digest, &sig).map_err(|_| {
                UpdaterError::InvalidSignature("minisign ED payload signature mismatch".to_string())
            })?;
        } else {
            key.verify(bytes, &sig).map_err(|_| {
                UpdaterError::InvalidSignature("minisign Ed payload signature mismatch".to_string())
            })?;
        }
    }

    let mut global_msg = Vec::with_capacity(64 + trusted.len());
    global_msg.extend_from_slice(&sig_array);
    global_msg.extend_from_slice(trusted.as_bytes());
    key.verify(&global_msg, &global_sig).map_err(|_| {
        UpdaterError::InvalidSignature("minisign global signature mismatch".to_string())
    })?;
    Ok(())
}

/// Verifies a minisign signature box against any key in `keyring` (`active` or
/// `next` rotation key). Succeeds if at least one key matches the signature's
/// key ID and passes Ed25519 + global trusted-comment verification.
pub fn verify_minisign_signature_box_with_keyring(
    keyring: &UpdaterKeyring,
    sig_b64: &str,
    payload: Option<&[u8]>,
    expected_file: &str,
    expected_version: &str,
) -> Result<(), UpdaterError> {
    let mut last_err = UpdaterError::InvalidSignature("updater keyring is empty".to_string());
    for pubkey_b64 in keyring.keys() {
        let (key_id, key_bytes) = parse_minisign_pubkey(pubkey_b64)?;
        match verify_minisign_signature_box(
            sig_b64,
            payload,
            expected_file,
            expected_version,
            &key_id,
            &key_bytes,
        ) {
            Ok(()) => return Ok(()),
            Err(err) => last_err = err,
        }
    }
    Err(last_err)
}

/// Verifies a detached minisign signature over `payload` against any key in
/// `keyring` (`active` or `next` rotation key).
pub fn verify_minisign_signature_with_keyring(
    keyring: &UpdaterKeyring,
    sig_b64: &str,
    payload: &[u8],
    expected_file: &str,
    expected_version: &str,
) -> Result<(), UpdaterError> {
    verify_minisign_signature_box_with_keyring(
        keyring,
        sig_b64,
        Some(payload),
        expected_file,
        expected_version,
    )
}

/// Builds the shared `rustls`-backed HTTPS-only `reqwest::Client` for manifest
/// and update payload downloads. Never bypasses the shared `ring` + OS roots
/// TLS configuration.
pub fn updater_http_client(timeout: Duration) -> Result<reqwest::Client, UpdaterError> {
    let builder = crate::tls::rustls_http_client_builder()
        .map_err(|e| UpdaterError::Network(format!("rustls client initialization failed: {e}")))?;
    builder
        .timeout(timeout)
        .https_only(true)
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(|e| UpdaterError::Network(format!("HTTP client build failed: {e}")))
}

/// Verifies and evaluates a signed `update-channels/<channel>.json` manifest
/// against a production [`UpdaterKeyring`] (`active` + optional `next` rotation
/// key), with explicit current channel, Labs entitlement gating, track-aware
/// downgrade policy, and optional entitlement broker origin allowlist.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_channel_manifest_with_keyring_and_broker(
    manifest_json: &str,
    current_version: &str,
    current_channel: ReleaseChannel,
    subscribed_channel: ReleaseChannel,
    target_platform: &str,
    keyring: &UpdaterKeyring,
    install_id: &str,
    mode: ChannelCheckMode,
    outcome: &PolicyLoadOutcome,
    entitlement: &LabsEntitlementState,
    downgrade_policy: DowngradePolicy,
    broker_origin: Option<&str>,
) -> Result<ChannelUpdateDecision, UpdaterError> {
    let mut effective_channel = subscribed_channel;
    let mut required_base_url: Option<&str> = None;

    match outcome {
        PolicyLoadOutcome::Rejected { reason, .. } => {
            return Err(UpdaterError::UpdatesDisabledByPolicy(reason.clone()));
        }
        PolicyLoadOutcome::Loaded { policy, path } => {
            if policy.updates_disabled == Some(true) {
                return Err(UpdaterError::UpdatesDisabledByPolicy(format!(
                    "updates_disabled is true in '{}'",
                    path.display()
                )));
            }
            if let Some(ref pinned_raw) = policy.pinned_channel {
                effective_channel = ReleaseChannel::parse(pinned_raw)?;
            }
            if let Some(ref base) = policy.custom_update_base_url {
                required_base_url = Some(base.as_str());
            }
        }
        PolicyLoadOutcome::Absent => {}
    }

    enforce_channel_entitlement(effective_channel, entitlement, now_unix_secs())?;

    let manifest: ChannelManifest = serde_json::from_str(manifest_json)
        .map_err(|e| UpdaterError::InvalidManifestJson(e.to_string()))?;
    if manifest.waylode.schema != WAYLODE_MANIFEST_SCHEMA {
        return Err(UpdaterError::InvalidManifestJson(format!(
            "unsupported waylode.schema {}",
            manifest.waylode.schema
        )));
    }
    if manifest.waylode.rollout.percent > 100 {
        return Err(UpdaterError::InvalidManifestJson(format!(
            "invalid rollout percent {}",
            manifest.waylode.rollout.percent
        )));
    }

    let meta_bytes = base64::engine::general_purpose::STANDARD
        .decode(manifest.waylode.meta.trim())
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid base64 waylode.meta: {e}")))?;
    let meta_file_name = format!("Waylode_{}_update-meta.json", manifest.version.trim());
    verify_minisign_signature_box_with_keyring(
        keyring,
        &manifest.waylode.meta_sig,
        Some(&meta_bytes),
        &meta_file_name,
        manifest.version.trim(),
    )?;

    let meta: SignedUpdateMeta = serde_json::from_slice(&meta_bytes).map_err(|e| {
        UpdaterError::InvalidManifestJson(format!("invalid waylode.meta JSON: {e}"))
    })?;
    if meta.schema != WAYLODE_MANIFEST_SCHEMA {
        return Err(UpdaterError::InvalidManifestJson(format!(
            "unsupported meta.schema {}",
            meta.schema
        )));
    }
    if meta.version.trim() != manifest.version.trim() {
        return Err(UpdaterError::InvalidSignature(format!(
            "signed meta version '{}' does not match manifest version '{}'",
            meta.version, manifest.version
        )));
    }
    let notes_hash = sha256_hex(manifest.notes.as_bytes());
    if notes_hash != meta.notes_sha256.trim().to_ascii_lowercase() {
        return Err(UpdaterError::InvalidSignature(
            "manifest notes SHA-256 does not match signed meta.notes_sha256".to_string(),
        ));
    }

    let manifest_channel = ReleaseChannel::parse(&manifest.waylode.channel)?;
    if !meta
        .channels
        .iter()
        .any(|c| ReleaseChannel::parse(c).ok() == Some(effective_channel))
    {
        return Err(UpdaterError::ChannelMismatch {
            subscribed: effective_channel,
            manifest: manifest_channel,
        });
    }

    let current = SemVer::parse(current_version)?;
    let candidate = SemVer::parse(&manifest.version)?;
    let is_downgrade = candidate < current;
    if is_downgrade {
        let auto_allowed = matches!(
            downgrade_policy,
            DowngradePolicy::AllowLabsToOss {
                reason: DowngradeReason::EntitlementRevoked
            }
        );
        let permitted = downgrade_policy.allows(current_channel.track(), effective_channel.track())
            && (mode == ChannelCheckMode::Manual || auto_allowed);
        if !permitted {
            return Err(UpdaterError::DowngradeRefused {
                current: current_version.to_string(),
                candidate: manifest.version.clone(),
            });
        }
    }

    let env_broker = configured_broker_origin();
    let effective_broker = broker_origin.or(env_broker.as_deref());
    let notes_url = resolve_and_verify_notes_url(
        &manifest.waylode.notes_url,
        &meta,
        effective_channel,
        required_base_url,
        effective_broker,
    )?;
    let (sha256, url, installer_file, signature) =
        if let Some(platform_entry) = manifest.platforms.get(target_platform) {
            let meta_platform = meta
                .platforms
                .get(target_platform)
                .ok_or_else(|| UpdaterError::MissingPlatform(target_platform.to_string()))?;

            let sha256 = meta_platform.sha256.trim().to_ascii_lowercase();
            if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(UpdaterError::InvalidSha256(meta_platform.sha256.clone()));
            }
            let url = validate_updater_url(
                &platform_entry.url,
                effective_channel,
                required_base_url,
                effective_broker,
            )?;

            verify_minisign_signature_box_with_keyring(
                keyring,
                &platform_entry.signature,
                None,
                &meta_platform.file,
                manifest.version.trim(),
            )?;
            (
                sha256,
                url,
                meta_platform.file.clone(),
                Some(platform_entry.signature.clone()),
            )
        } else if let Some(arch) = headless_suite_arch_for_platform(target_platform) {
            let (lock_url, _) = suite_lockfile_urls(
                manifest.version.trim(),
                effective_channel,
                required_base_url,
                effective_broker,
            )?;
            let expected_asset = headless_suite_archive_name(manifest.version.trim(), arch)
                .ok_or_else(|| UpdaterError::MissingPlatform(target_platform.to_string()))?;
            (String::new(), lock_url, expected_asset, None)
        } else {
            return Err(UpdaterError::MissingPlatform(target_platform.to_string()));
        };

    let bucket = rollout_bucket(install_id, manifest.version.trim());
    let is_newer = candidate > current;
    let eligible_transition = is_newer || is_downgrade;
    let offer_update = eligible_transition
        && match mode {
            ChannelCheckMode::Manual => true,
            ChannelCheckMode::Automatic => {
                !manifest.waylode.halted && bucket < manifest.waylode.rollout.percent
            }
        };

    let version = manifest.version.trim().to_string();
    let verified_target =
        signature
            .filter(|_| offer_update)
            .map(|signature| VerifiedUpdaterTarget {
                version: version.clone(),
                channel: effective_channel,
                platform: target_platform.to_string(),
                url: url.clone(),
                signature,
                sha256: sha256.clone(),
                file_name: installer_file.clone(),
                notes_url: notes_url.clone(),
                critical: meta.critical,
            });

    Ok(ChannelUpdateDecision {
        offer_update,
        is_newer,
        is_downgrade,
        halted: manifest.waylode.halted,
        halt_reason: manifest.waylode.halt_reason,
        rollout_percent: manifest.waylode.rollout.percent,
        rollout_bucket: bucket,
        critical: meta.critical,
        min_supported: meta.min_supported,
        notes: manifest.notes,
        notes_url,
        installer_file,
        validated: ValidatedUpdate {
            version,
            channel: effective_channel,
            sha256,
            url,
            signature_verified: true,
        },
        verified_target,
    })
}

/// Verifies and evaluates a signed `update-channels/<channel>.json` manifest
/// against a production [`UpdaterKeyring`] (`active` + optional `next` rotation
/// key), with explicit current channel, Labs entitlement gating, and
/// track-aware downgrade policy.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_channel_manifest_with_keyring(
    manifest_json: &str,
    current_version: &str,
    current_channel: ReleaseChannel,
    subscribed_channel: ReleaseChannel,
    target_platform: &str,
    keyring: &UpdaterKeyring,
    install_id: &str,
    mode: ChannelCheckMode,
    outcome: &PolicyLoadOutcome,
    entitlement: &LabsEntitlementState,
    downgrade_policy: DowngradePolicy,
) -> Result<ChannelUpdateDecision, UpdaterError> {
    evaluate_channel_manifest_with_keyring_and_broker(
        manifest_json,
        current_version,
        current_channel,
        subscribed_channel,
        target_platform,
        keyring,
        install_id,
        mode,
        outcome,
        entitlement,
        downgrade_policy,
        None,
    )
}

/// Verifies and evaluates a signed `update-channels/<channel>.json` manifest
/// with explicit current channel, Labs entitlement gating, and track-aware
/// downgrade policy.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_channel_manifest_with_options(
    manifest_json: &str,
    current_version: &str,
    current_channel: ReleaseChannel,
    subscribed_channel: ReleaseChannel,
    target_platform: &str,
    pubkey_b64: &str,
    install_id: &str,
    mode: ChannelCheckMode,
    outcome: &PolicyLoadOutcome,
    entitlement: &LabsEntitlementState,
    downgrade_policy: DowngradePolicy,
) -> Result<ChannelUpdateDecision, UpdaterError> {
    let keyring = UpdaterKeyring::from_verification_key(pubkey_b64);
    evaluate_channel_manifest_with_keyring(
        manifest_json,
        current_version,
        current_channel,
        subscribed_channel,
        target_platform,
        &keyring,
        install_id,
        mode,
        outcome,
        entitlement,
        downgrade_policy,
    )
}

/// Backward-compatible wrapper over [`evaluate_channel_manifest_with_options`]
/// for callers that have already verified entitlement externally.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_channel_manifest(
    manifest_json: &str,
    current_version: &str,
    subscribed_channel: ReleaseChannel,
    target_platform: &str,
    pubkey_b64: &str,
    install_id: &str,
    mode: ChannelCheckMode,
    outcome: &PolicyLoadOutcome,
) -> Result<ChannelUpdateDecision, UpdaterError> {
    evaluate_channel_manifest_with_options(
        manifest_json,
        current_version,
        subscribed_channel,
        subscribed_channel,
        target_platform,
        pubkey_b64,
        install_id,
        mode,
        outcome,
        &LabsEntitlementState::Entitled {
            subject: None,
            expires_at_unix: None,
        },
        DowngradePolicy::Disallow,
    )
}

/// Cross-repo schema numbers committed inside `suite-lock.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SuiteLockSchemas {
    pub devmap_store_schema: u64,
    pub dc_store_schema: u64,
    pub workbench_schema: u64,
}

/// Per-component metadata inside `suite-lock.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SuiteLockComponent {
    pub repo: String,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub rev: Option<String>,
    pub schemas: SuiteLockSchemas,
}

/// Single downloadable suite asset entry inside `suite-lock.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SuiteLockAsset {
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub format: String,
    pub binaries: Vec<String>,
}

/// Target-specific asset list inside `suite-lock.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SuiteLockTarget {
    pub assets: Vec<SuiteLockAsset>,
}

/// Signed `suite-lock.json` pinning cross-repo schemas and verified suite
/// archive digests for headless Linux suite updates.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SuiteLockfile {
    pub schema_version: u32,
    pub suite_version: String,
    pub repo: String,
    pub schemas: SuiteLockSchemas,
    pub components: BTreeMap<String, SuiteLockComponent>,
    pub targets: BTreeMap<String, SuiteLockTarget>,
}

/// Parses and validates a `suite-lock.json` document: enforces `schema_version == 1`,
/// cross-repo schema compatibility across `waylode`, `devcouncil`, and `manvi`,
/// HTTPS-only asset URLs, safe asset names, and non-zero 64-hex SHA-256 digests.
pub fn parse_and_validate_suite_lockfile(raw_json: &str) -> Result<SuiteLockfile, UpdaterError> {
    let lock: SuiteLockfile = serde_json::from_str(raw_json)
        .map_err(|e| UpdaterError::InvalidManifestJson(format!("invalid suite-lock.json: {e}")))?;
    if lock.schema_version != 1 {
        return Err(UpdaterError::InvalidManifestJson(format!(
            "unsupported suite-lock.json schema_version {}",
            lock.schema_version
        )));
    }
    for required in ["waylode", "devcouncil", "manvi"] {
        let comp = lock.components.get(required).ok_or_else(|| {
            UpdaterError::InvalidManifestJson(format!(
                "suite-lock.json missing required component '{required}'"
            ))
        })?;
        if comp.schemas != lock.schemas {
            return Err(UpdaterError::InvalidManifestJson(format!(
                "suite-lock.json schema mismatch for component '{required}'"
            )));
        }
    }
    for (target, entry) in &lock.targets {
        if entry.assets.is_empty() {
            return Err(UpdaterError::InvalidManifestJson(format!(
                "suite-lock.json target '{target}' has no assets"
            )));
        }
        for asset in &entry.assets {
            validate_https_url(&asset.url)?;
            if asset.name.is_empty()
                || asset.name.contains('/')
                || asset.name.contains('\\')
                || asset.name.contains("..")
                || asset.name.contains('\0')
            {
                return Err(UpdaterError::InvalidManifestJson(format!(
                    "unsafe asset name '{}' in suite-lock.json",
                    asset.name
                )));
            }
            let sha = asset.sha256.trim().to_ascii_lowercase();
            if sha.len() != 64
                || !sha.chars().all(|c| c.is_ascii_hexdigit())
                || sha.chars().all(|c| c == '0')
            {
                return Err(UpdaterError::InvalidSha256(asset.sha256.clone()));
            }
            if asset.format != "tar.gz" && asset.format != "zip" && asset.format != "binary" {
                return Err(UpdaterError::InvalidManifestJson(format!(
                    "unsupported suite-lock.json asset format '{}'",
                    asset.format
                )));
            }
            if asset.binaries.is_empty() {
                return Err(UpdaterError::InvalidManifestJson(format!(
                    "suite-lock.json asset '{}' lists no binaries",
                    asset.name
                )));
            }
            for bin in &asset.binaries {
                if bin.is_empty()
                    || bin.contains('/')
                    || bin.contains('\\')
                    || bin.contains("..")
                    || bin.contains('\0')
                {
                    return Err(UpdaterError::InvalidManifestJson(format!(
                        "unsafe binary name '{bin}' in suite-lock.json"
                    )));
                }
            }
        }
    }
    Ok(lock)
}

/// Pinned GitHub Actions OIDC issuer required when verifying keyless Sigstore
/// bundles for `suite-lock.json`.
pub const SIGSTORE_GITHUB_OIDC_ISSUER: &str = "https://token.actions.githubusercontent.com";

/// Maximum accepted byte length of a fetched `suite-lock.json` document (1 MiB).
const MAX_SUITE_LOCK_BYTES: usize = 1024 * 1024;

/// Maximum accepted byte length of a fetched `suite-lock.json.sigstore.json` bundle (4 MiB).
const MAX_SIGSTORE_BUNDLE_BYTES: usize = 4 * 1024 * 1024;

/// Timeout for invoking `cosign verify-blob` on `suite-lock.json`.
const COSIGN_VERIFY_TIMEOUT: Duration = Duration::from_secs(30);

/// Returns the canonical GitHub release tag for a verified manifest version.
pub fn release_tag_for_version(version: &str) -> String {
    let trimmed = version.trim();
    if trimmed.contains("-labs.") {
        if trimmed.starts_with("labs-") {
            trimmed.to_string()
        } else {
            format!("labs-{trimmed}")
        }
    } else if let Some((_, date)) = trimmed.split_once("-nightly.") {
        format!("nightly-{date}")
    } else if trimmed.starts_with('v') {
        trimmed.to_string()
    } else {
        format!("v{trimmed}")
    }
}

/// Returns the musl target triple in `suite-lock.json` for a headless Linux
/// architecture (`x86_64` or `aarch64`).
pub fn headless_suite_musl_target(arch: &str) -> Result<&'static str, UpdaterError> {
    match arch {
        "x86_64" => Ok("x86_64-unknown-linux-musl"),
        "aarch64" => Ok("aarch64-unknown-linux-musl"),
        other => Err(UpdaterError::MissingPlatform(other.to_string())),
    }
}

/// Returns the published headless Linux suite musl archive filename for
/// `(version, arch)`: `waylode-suite-<version>-<arch>-unknown-linux-musl.tar.gz`.
pub fn headless_suite_archive_name(version: &str, arch: &str) -> Option<String> {
    let target = headless_suite_musl_target(arch).ok()?;
    let clean_version = version.trim().strip_prefix('v').unwrap_or(version.trim());
    if clean_version.is_empty() {
        return None;
    }
    Some(format!("waylode-suite-{clean_version}-{target}.tar.gz"))
}

/// Returns the architecture (`"x86_64"` or `"aarch64"`) when `target_platform`
/// identifies a headless Linux suite platform key.
pub fn headless_suite_arch_for_platform(target_platform: &str) -> Option<&'static str> {
    if headless_suite_platform_candidates("x86_64").contains(&target_platform) {
        Some("x86_64")
    } else if headless_suite_platform_candidates("aarch64").contains(&target_platform) {
        Some("aarch64")
    } else {
        None
    }
}

/// Returns the pinned GitHub Actions release workflow identity URI for `tag`.
pub fn suite_lockfile_workflow_identity(tag: &str) -> String {
    let repo_base = REPOSITORY_URL
        .trim_end_matches(".git")
        .trim_end_matches('/');
    format!("{repo_base}/.github/workflows/release.yml@refs/tags/{tag}")
}

/// Builds and validates allowlisted HTTPS URLs for `suite-lock.json` and
/// `suite-lock.json.sigstore.json` at the release tag resolved from `version`.
pub fn suite_lockfile_urls(
    version: &str,
    channel: ReleaseChannel,
    custom_base_url: Option<&str>,
    broker_origin: Option<&str>,
) -> Result<(String, String), UpdaterError> {
    let tag = release_tag_for_version(version);
    if tag.is_empty()
        || tag.contains('/')
        || tag.contains('\\')
        || tag.contains("..")
        || tag.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(UpdaterError::InvalidVersion(version.to_string()));
    }
    let encoded_tag = crate::github::percent_encode_tag(&tag);
    let (raw_lock_url, raw_bundle_url) = if let Some(base) = custom_base_url {
        let normalized = base.trim_end_matches('/');
        (
            format!("{normalized}/{encoded_tag}/suite-lock.json"),
            format!("{normalized}/{encoded_tag}/suite-lock.json.sigstore.json"),
        )
    } else if channel.requires_labs_entitlement() {
        if let Some(origin) = broker_origin {
            let normalized = origin.trim_end_matches('/');
            (
                format!("{normalized}/v1/updates/download/{encoded_tag}/suite-lock.json"),
                format!(
                    "{normalized}/v1/updates/download/{encoded_tag}/suite-lock.json.sigstore.json"
                ),
            )
        } else {
            let repo_base = REPOSITORY_URL
                .trim_end_matches(".git")
                .trim_end_matches('/');
            (
                format!("{repo_base}/releases/download/{encoded_tag}/suite-lock.json"),
                format!(
                    "{repo_base}/releases/download/{encoded_tag}/suite-lock.json.sigstore.json"
                ),
            )
        }
    } else {
        let repo_base = REPOSITORY_URL
            .trim_end_matches(".git")
            .trim_end_matches('/');
        (
            format!("{repo_base}/releases/download/{encoded_tag}/suite-lock.json"),
            format!("{repo_base}/releases/download/{encoded_tag}/suite-lock.json.sigstore.json"),
        )
    };
    let lock_url = validate_updater_url(&raw_lock_url, channel, custom_base_url, broker_origin)?;
    let bundle_url =
        validate_updater_url(&raw_bundle_url, channel, custom_base_url, broker_origin)?;
    Ok((lock_url, bundle_url))
}

/// Performs structural fail-closed pre-validation on a `suite-lock.json.sigstore.json`
/// bundle and checks that any embedded `messageSignature.messageDigest.digest`
/// matches the SHA-256 digest of `lockfile_bytes`.
pub fn validate_sigstore_bundle_structure(
    lockfile_bytes: &[u8],
    bundle_bytes: &[u8],
) -> Result<(), UpdaterError> {
    if lockfile_bytes.is_empty() || lockfile_bytes.len() > MAX_SUITE_LOCK_BYTES {
        return Err(UpdaterError::InvalidSignature(
            "suite-lock.json is empty or exceeds maximum allowed size".to_string(),
        ));
    }
    if bundle_bytes.is_empty() || bundle_bytes.len() > MAX_SIGSTORE_BUNDLE_BYTES {
        return Err(UpdaterError::InvalidSignature(
            "suite-lock.json.sigstore.json is empty or exceeds maximum allowed size".to_string(),
        ));
    }
    let doc: serde_json::Value = serde_json::from_slice(bundle_bytes).map_err(|e| {
        UpdaterError::InvalidSignature(format!("malformed Sigstore bundle JSON: {e}"))
    })?;
    let Some(obj) = doc.as_object() else {
        return Err(UpdaterError::InvalidSignature(
            "Sigstore bundle must be a JSON object".to_string(),
        ));
    };
    let media_type = obj
        .get("mediaType")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if !media_type.contains("sigstore.bundle") {
        return Err(UpdaterError::InvalidSignature(
            "Sigstore bundle missing valid sigstore.bundle mediaType".to_string(),
        ));
    }
    if obj
        .get("verificationMaterial")
        .and_then(|v| v.as_object())
        .is_none()
    {
        return Err(UpdaterError::InvalidSignature(
            "Sigstore bundle missing verificationMaterial".to_string(),
        ));
    }
    let Some(msg_sig) = obj.get("messageSignature").and_then(|v| v.as_object()) else {
        return Err(UpdaterError::InvalidSignature(
            "Sigstore bundle missing messageSignature".to_string(),
        ));
    };
    let sig_b64 = msg_sig
        .get("signature")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if sig_b64.is_empty()
        || base64::engine::general_purpose::STANDARD
            .decode(sig_b64)
            .is_err()
    {
        return Err(UpdaterError::InvalidSignature(
            "Sigstore bundle missing valid base64 messageSignature.signature".to_string(),
        ));
    }
    if let Some(digest_obj) = msg_sig.get("messageDigest").and_then(|v| v.as_object()) {
        let alg = digest_obj
            .get("algorithm")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if alg != "SHA2_256" {
            return Err(UpdaterError::InvalidSignature(format!(
                "unsupported Sigstore messageDigest algorithm '{alg}'"
            )));
        }
        let digest_b64 = digest_obj
            .get("digest")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(digest_b64)
            .map_err(|e| {
                UpdaterError::InvalidSignature(format!(
                    "invalid base64 messageDigest.digest in Sigstore bundle: {e}"
                ))
            })?;
        let actual_digest = Sha256::digest(lockfile_bytes);
        if decoded.as_slice() != actual_digest.as_slice() {
            return Err(UpdaterError::InvalidSignature(
                "Sigstore bundle messageDigest does not match suite-lock.json SHA-256".to_string(),
            ));
        }
    }
    Ok(())
}

/// Verifies `suite-lock.json` against its Sigstore bundle using an injectable
/// verifier callback, enforcing bundle structure and pinned GitHub OIDC issuer
/// and release workflow identity before invoking the verifier.
pub fn verify_suite_lockfile_sigstore_bundle_with_verifier<F>(
    lockfile_bytes: &[u8],
    bundle_bytes: &[u8],
    tag: &str,
    verifier: F,
) -> Result<(), UpdaterError>
where
    F: FnOnce(&[u8], &[u8], &str, &str) -> Result<(), UpdaterError>,
{
    validate_sigstore_bundle_structure(lockfile_bytes, bundle_bytes)?;
    let expected_identity = suite_lockfile_workflow_identity(tag);
    if !expected_identity.starts_with("https://github.com/")
        || !expected_identity.contains("/.github/workflows/release.yml@refs/tags/")
    {
        return Err(UpdaterError::InvalidSignature(format!(
            "invalid pinned Sigstore workflow identity '{expected_identity}'"
        )));
    }
    verifier(
        lockfile_bytes,
        bundle_bytes,
        &expected_identity,
        SIGSTORE_GITHUB_OIDC_ISSUER,
    )
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Invokes a `cosign`-compatible binary (`cosign verify-blob`) to verify
/// `lockfile_bytes` and `bundle_bytes` against `expected_identity` and
/// `expected_oidc_issuer`. Always fails closed on missing binary or non-zero exit.
pub fn verify_suite_lockfile_with_cosign_binary(
    cosign_bin: &str,
    lockfile_bytes: &[u8],
    bundle_bytes: &[u8],
    expected_identity: &str,
    expected_oidc_issuer: &str,
) -> Result<(), UpdaterError> {
    if expected_oidc_issuer != SIGSTORE_GITHUB_OIDC_ISSUER {
        return Err(UpdaterError::InvalidSignature(format!(
            "unexpected Sigstore OIDC issuer '{expected_oidc_issuer}'"
        )));
    }
    let nonce = format!(
        "waylode-sigstore-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let tmp_dir = std::env::temp_dir().join(nonce);
    ensure_private_dir(&tmp_dir)?;
    let _guard = TempDirGuard(tmp_dir.clone());

    let lock_path = tmp_dir.join("suite-lock.json");
    let bundle_path = tmp_dir.join("suite-lock.json.sigstore.json");
    write_private_atomic(&lock_path, lockfile_bytes)?;
    write_private_atomic(&bundle_path, bundle_bytes)?;

    let lock_str = lock_path.to_string_lossy().into_owned();
    let bundle_str = bundle_path.to_string_lossy().into_owned();
    let out = crate::engine::process::capture_command(
        cosign_bin,
        &[
            "verify-blob",
            "--bundle",
            &bundle_str,
            "--certificate-identity",
            expected_identity,
            "--certificate-oidc-issuer",
            expected_oidc_issuer,
            &lock_str,
        ],
        None,
        COSIGN_VERIFY_TIMEOUT,
        &[("LC_ALL", "C")],
    )
    .map_err(|e| {
        UpdaterError::InvalidSignature(format!(
            "Sigstore verification of suite-lock.json requires `cosign` (fail-closed): {}",
            e.into_message()
        ))
    })?;

    if !out.success {
        let stderr = out.stderr_text();
        let detail = stderr.trim();
        return Err(UpdaterError::InvalidSignature(format!(
            "Sigstore verification failed for suite-lock.json (exit {}): {}",
            out.status_code,
            if detail.is_empty() {
                "bundle verification rejected"
            } else {
                detail
            }
        )));
    }
    Ok(())
}

/// Verifies `suite-lock.json` against `suite-lock.json.sigstore.json` using
/// `cosign verify-blob` pinned to GitHub OIDC and the release workflow identity.
pub fn verify_suite_lockfile_sigstore_bundle(
    lockfile_bytes: &[u8],
    bundle_bytes: &[u8],
    tag: &str,
) -> Result<(), UpdaterError> {
    verify_suite_lockfile_sigstore_bundle_with_verifier(
        lockfile_bytes,
        bundle_bytes,
        tag,
        |lock, bundle, identity, issuer| {
            verify_suite_lockfile_with_cosign_binary("cosign", lock, bundle, identity, issuer)
        },
    )
}

/// Verifies a `suite-lock.json` + Sigstore bundle pair, parses and validates
/// cross-repo schemas with [`parse_and_validate_suite_lockfile`], checks
/// version parity with `expected_version`, enforces allowlisted HTTPS URLs on
/// every asset in the target entry, and returns the musl suite `.tar.gz` asset.
#[allow(clippy::too_many_arguments)]
pub fn resolve_verified_suite_lockfile_asset<F>(
    lockfile_bytes: &[u8],
    bundle_bytes: &[u8],
    expected_version: &str,
    arch: &str,
    channel: ReleaseChannel,
    custom_base_url: Option<&str>,
    broker_origin: Option<&str>,
    verifier: F,
) -> Result<SuiteLockAsset, UpdaterError>
where
    F: FnOnce(&[u8], &[u8], &str, &str) -> Result<(), UpdaterError>,
{
    let tag = release_tag_for_version(expected_version);
    verify_suite_lockfile_sigstore_bundle_with_verifier(
        lockfile_bytes,
        bundle_bytes,
        &tag,
        verifier,
    )?;

    let raw = std::str::from_utf8(lockfile_bytes).map_err(|e| {
        UpdaterError::InvalidManifestJson(format!("suite-lock.json is not UTF-8: {e}"))
    })?;
    let lock = parse_and_validate_suite_lockfile(raw)?;

    let expected_norm = expected_version
        .trim()
        .strip_prefix('v')
        .unwrap_or(expected_version.trim());
    let lock_norm = lock
        .suite_version
        .trim()
        .strip_prefix('v')
        .unwrap_or(lock.suite_version.trim());
    if lock_norm != expected_norm {
        return Err(UpdaterError::InvalidManifestJson(format!(
            "suite-lock.json suite_version '{}' does not match verified channel version '{}'",
            lock.suite_version, expected_version
        )));
    }

    // Enforce allowlisted HTTPS URLs on every archive URL across all targets in the lockfile.
    for target in lock.targets.values() {
        for asset in &target.assets {
            validate_updater_url(&asset.url, channel, custom_base_url, broker_origin)?;
        }
    }

    let musl_target = headless_suite_musl_target(arch)?;
    let target_entry = lock
        .targets
        .get(musl_target)
        .ok_or_else(|| UpdaterError::MissingPlatform(musl_target.to_string()))?;

    let mut chosen: Option<SuiteLockAsset> = None;
    for asset in &target_entry.assets {
        let validated_url =
            validate_updater_url(&asset.url, channel, custom_base_url, broker_origin)?;
        if asset.format == "tar.gz"
            && (chosen.is_none() || asset.name.starts_with("waylode-suite-"))
        {
            let mut normalized = asset.clone();
            normalized.url = validated_url;
            normalized.sha256 = asset.sha256.trim().to_ascii_lowercase();
            chosen = Some(normalized);
        }
    }

    chosen.ok_or_else(|| {
        UpdaterError::InvalidManifestJson(format!(
            "suite-lock.json target '{musl_target}' has no tar.gz suite archive"
        ))
    })
}

async fn fetch_bounded_https_bytes(
    client: &reqwest::Client,
    url: &str,
    max_bytes: usize,
    bearer_token: Option<&str>,
    label: &str,
) -> Result<Vec<u8>, UpdaterError> {
    let mut req = client.get(url);
    if let Some(token) = bearer_token {
        req = req.bearer_auth(token);
    }
    let mut resp = req
        .send()
        .await
        .map_err(|e| UpdaterError::Network(format!("failed to fetch {label}: {e}")))?;
    if !resp.status().is_success() {
        return Err(UpdaterError::Network(format!(
            "fetching {label} returned HTTP {}",
            resp.status()
        )));
    }
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err(UpdaterError::PayloadTooLarge {
                size: len,
                max: max_bytes as u64,
            });
        }
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| UpdaterError::Network(format!("failed to read {label}: {e}")))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(UpdaterError::PayloadTooLarge {
                size: buf.len().saturating_add(chunk.len()) as u64,
                max: max_bytes as u64,
            });
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// A verified musl archive asset and the signed documents that pin it.
#[derive(Debug, Clone)]
pub struct VerifiedSuiteLock {
    pub asset: SuiteLockAsset,
    lockfile_bytes: Vec<u8>,
    bundle_bytes: Vec<u8>,
}

/// Fetches `suite-lock.json` and `suite-lock.json.sigstore.json` from the
/// allowlisted release tag resolved from `expected_version`, verifies the
/// Sigstore bundle against GitHub OIDC and the release workflow identity,
/// validates cross-repo schemas, and returns the pinned musl archive asset.
pub async fn fetch_and_verify_headless_suite_asset_async(
    expected_version: &str,
    arch: &str,
    channel: ReleaseChannel,
    custom_base_url: Option<&str>,
    broker: Option<&UpdaterBrokerConfig>,
) -> Result<SuiteLockAsset, UpdaterError> {
    fetch_and_verify_suite_lock_async(expected_version, arch, channel, custom_base_url, broker)
        .await
        .map(|lock| lock.asset)
}

/// [`fetch_and_verify_headless_suite_asset_async`], keeping the documents so that
/// [`persist_staged_suite_lock`] can hand them on.
pub async fn fetch_and_verify_suite_lock_async(
    expected_version: &str,
    arch: &str,
    channel: ReleaseChannel,
    custom_base_url: Option<&str>,
    broker: Option<&UpdaterBrokerConfig>,
) -> Result<VerifiedSuiteLock, UpdaterError> {
    let broker_origin = broker.map(|b| b.base_url.as_str());
    let (lock_url, bundle_url) =
        suite_lockfile_urls(expected_version, channel, custom_base_url, broker_origin)?;
    let client = updater_http_client(MANIFEST_FETCH_TIMEOUT)?;
    let use_broker = channel.requires_labs_entitlement() && custom_base_url.is_none();
    let bearer = if use_broker {
        broker.map(|b| b.bearer_token.as_str())
    } else {
        None
    };

    let lock_bytes = fetch_bounded_https_bytes(
        &client,
        &lock_url,
        MAX_SUITE_LOCK_BYTES,
        bearer,
        "suite-lock.json",
    )
    .await?;
    let bundle_bytes = fetch_bounded_https_bytes(
        &client,
        &bundle_url,
        MAX_SIGSTORE_BUNDLE_BYTES,
        bearer,
        "suite-lock.json.sigstore.json",
    )
    .await?;

    let asset = resolve_verified_suite_lockfile_asset(
        &lock_bytes,
        &bundle_bytes,
        expected_version,
        arch,
        channel,
        custom_base_url,
        broker_origin,
        |lock, bundle, identity, issuer| {
            verify_suite_lockfile_with_cosign_binary("cosign", lock, bundle, identity, issuer)
        },
    )?;
    Ok(VerifiedSuiteLock {
        asset,
        lockfile_bytes: lock_bytes,
        bundle_bytes,
    })
}

/// Verifies `archive_bytes` against `asset.sha256` (failing closed on mismatch
/// before touching disk) and extracts the `.tar.gz` suite archive safely into a
/// private staging directory.
pub fn stage_and_extract_verified_suite_archive(
    staging_dir: &Path,
    asset: &SuiteLockAsset,
    archive_bytes: &[u8],
) -> Result<PathBuf, UpdaterError> {
    let size = archive_bytes.len() as u64;
    if size > MAX_PAYLOAD_BYTES {
        return Err(UpdaterError::PayloadTooLarge {
            size,
            max: MAX_PAYLOAD_BYTES,
        });
    }
    let expected_sha = asset.sha256.trim().to_ascii_lowercase();
    if expected_sha.len() != 64 || !expected_sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(UpdaterError::InvalidSha256(asset.sha256.clone()));
    }
    let actual_sha = sha256_hex(archive_bytes);
    if actual_sha != expected_sha {
        return Err(UpdaterError::PayloadDigestMismatch {
            expected: expected_sha,
            actual: actual_sha,
        });
    }
    ensure_private_staging_dir(staging_dir)?;
    let extracted_dir = staging_dir.join("suite-lock-extracted");
    refuse_if_symlink(&extracted_dir)?;
    remove_path_if_exists(&extracted_dir)?;
    ensure_private_dir(&extracted_dir)?;
    extract_suite_tar_gz_safe(archive_bytes, &extracted_dir)?;
    let binaries = hash_suite_tar_gz_entries(archive_bytes)?;
    persist_staged_suite_verification(
        staging_dir,
        &asset.name,
        &actual_sha,
        archive_bytes,
        binaries,
    )?;
    Ok(extracted_dir)
}

/// Downloads a verified [`SuiteLockAsset`] over allowlisted `rustls`-backed
/// HTTPS, checks its SHA-256 digest against the lockfile pin before writing to
/// disk, and extracts it safely via [`extract_suite_tar_gz_safe`].
pub async fn download_and_extract_verified_suite_asset_async(
    staging_dir: &Path,
    asset: &SuiteLockAsset,
    channel: ReleaseChannel,
    custom_base_url: Option<&str>,
    broker: Option<&UpdaterBrokerConfig>,
) -> Result<PathBuf, UpdaterError> {
    let broker_origin = broker.map(|b| b.base_url.as_str());
    let url = validate_updater_url(&asset.url, channel, custom_base_url, broker_origin)?;
    let client = updater_http_client(PAYLOAD_DOWNLOAD_TIMEOUT)?;
    let mut resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| UpdaterError::Network(format!("suite archive download failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(UpdaterError::Network(format!(
            "suite archive '{}' download returned HTTP {}",
            asset.name,
            resp.status()
        )));
    }
    if let Some(len) = resp.content_length() {
        if len > MAX_PAYLOAD_BYTES {
            return Err(UpdaterError::PayloadTooLarge {
                size: len,
                max: MAX_PAYLOAD_BYTES,
            });
        }
        ensure_private_staging_dir(staging_dir)?;
        check_disk_space(staging_dir, len, None)?;
    }

    let mut buffer = Vec::new();
    let mut total_bytes: u64 = 0;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| UpdaterError::Network(format!("failed to stream suite archive chunk: {e}")))?
    {
        total_bytes = total_bytes.saturating_add(chunk.len() as u64);
        if total_bytes > MAX_PAYLOAD_BYTES {
            return Err(UpdaterError::PayloadTooLarge {
                size: total_bytes,
                max: MAX_PAYLOAD_BYTES,
            });
        }
        buffer.extend_from_slice(&chunk);
    }

    stage_and_extract_verified_suite_archive(staging_dir, asset, &buffer)
}

/// Candidate platform keys in a signed channel manifest for a headless Linux
/// suite on `arch`, ordered from most specific to fallback target triples.
pub fn headless_suite_platform_candidates(arch: &str) -> &'static [&'static str] {
    match arch {
        "x86_64" => &[
            "linux-x86_64-headless-suite",
            "linux-x86_64-suite",
            "x86_64-unknown-linux-musl",
            "x86_64-unknown-linux-gnu",
        ],
        "aarch64" => &[
            "linux-aarch64-headless-suite",
            "linux-aarch64-suite",
            "aarch64-unknown-linux-musl",
            "aarch64-unknown-linux-gnu",
        ],
        _ => &[],
    }
}

/// Resolves the best headless Linux suite platform key present in `manifest`.
pub fn resolve_headless_suite_target_key<'a>(
    manifest: &'a ChannelManifest,
    arch: &str,
) -> Option<&'a str> {
    headless_suite_platform_candidates(arch)
        .iter()
        .copied()
        .find(|candidate| manifest.platforms.contains_key(*candidate))
}

/// Returns the installer-suffixed platform target key for `(os, arch, install_kind)`.
pub fn updater_target_for(os: &str, arch: &str, install_kind: InstallKind) -> &'static str {
    match (os, arch, install_kind) {
        ("macos", "aarch64", _) => "darwin-aarch64-app",
        ("macos", "x86_64", _) => "darwin-x86_64-app",
        ("windows", "x86_64", _) => "windows-x86_64-nsis",
        ("windows", "aarch64", _) => "windows-aarch64-nsis",
        ("linux", "x86_64", InstallKind::LinuxHeadlessSuite) => "linux-x86_64-headless-suite",
        ("linux", "aarch64", InstallKind::LinuxHeadlessSuite) => "linux-aarch64-headless-suite",
        ("linux", "x86_64", _) => "linux-x86_64-appimage",
        ("linux", "aarch64", _) => "linux-aarch64-appimage",
        _ => "unknown",
    }
}

/// Returns the installer-suffixed platform target key for this host.
pub fn current_updater_target() -> &'static str {
    updater_target_for(
        std::env::consts::OS,
        std::env::consts::ARCH,
        InstallKind::from_install_method(detect_install_method()),
    )
}

/// Co-located suite companion binaries whose presence alongside the running
/// Waylode executable identifies a custom-prefix `linux_headless_suite` install.
const HEADLESS_SUITE_COMPANION_BINARIES: &[&str] = &[
    "wayloded",
    "waylode-mcp",
    "waylode-hook",
    "waylode-ptyd",
    "devcouncil",
    "devmap",
    "dcstore",
    "dcverify",
    "dcgrep",
    "dcredact",
    "dc-compat",
    "manvi",
];

fn is_cargo_target_profile_dir(dir: &Path) -> bool {
    dir.join(".fingerprint").is_dir() && dir.join("deps").is_dir()
}

fn dir_has_colocated_suite_companions(exe_path: &Path) -> bool {
    let Some(dir) = exe_path.parent() else {
        return false;
    };
    if !dir.is_dir() || is_cargo_target_profile_dir(dir) {
        return false;
    }
    let exe_name = exe_path.file_name().and_then(|n| n.to_str());
    HEADLESS_SUITE_COMPANION_BINARIES.iter().any(|&companion| {
        if exe_name == Some(companion) {
            return false;
        }
        let candidate = dir.join(companion);
        std::fs::symlink_metadata(&candidate).is_ok_and(|meta| meta.file_type().is_file())
    })
}

fn exe_dir_matches_absolute_waylode_bin_dir(
    exe_path: &Path,
    waylode_bin_dir: Option<&Path>,
) -> bool {
    let Some(bin_dir) = waylode_bin_dir else {
        return false;
    };
    if bin_dir.as_os_str().is_empty() || !bin_dir.is_absolute() {
        return false;
    }
    let Some(exe_dir) = exe_path.parent() else {
        return false;
    };
    if exe_dir == bin_dir {
        return true;
    }
    match (
        std::fs::canonicalize(exe_dir),
        std::fs::canonicalize(bin_dir),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Pure, testable Linux install-method classifier with explicit `WAYLODE_BIN_DIR`.
///
/// Precedence:
/// 1. `APPIMAGE` environment variable -> `"linux_appimage"`.
/// 2. Debian package metadata (`/var/lib/dpkg/info/waylode.list`) -> `"linux_deb"`.
/// 3. Verified Waylode RPM package ownership (`rpm_db_exists && rpm_owns_waylode`) -> `"linux_rpm"`.
/// 4. Non-AppImage, non-package-managed binaries installed under `/usr/local/bin`,
///    `$HOME/.local/bin`, `/opt`, matching an absolute `WAYLODE_BIN_DIR`, or
///    co-located with suite companion binaries -> `"linux_headless_suite"`.
/// 5. Otherwise -> `"unknown"`.
pub fn detect_linux_install_method_with_bin_dir(
    appimage_env: Option<&str>,
    deb_list_exists: bool,
    rpm_db_exists: bool,
    rpm_owns_waylode: bool,
    exe_path: Option<&Path>,
    home_dir: Option<&Path>,
    waylode_bin_dir: Option<&Path>,
) -> &'static str {
    if appimage_env.is_some_and(|v| !v.is_empty()) {
        return "linux_appimage";
    }
    if deb_list_exists {
        return "linux_deb";
    }
    if rpm_db_exists && rpm_owns_waylode {
        return "linux_rpm";
    }
    if let Some(exe) = exe_path {
        let in_usr_local_bin = exe.starts_with(Path::new("/usr/local/bin"));
        let in_opt = exe.starts_with(Path::new("/opt"));
        let in_home_local_bin = home_dir
            .filter(|h| !h.as_os_str().is_empty())
            .is_some_and(|h| exe.starts_with(h.join(".local").join("bin")));
        let in_waylode_bin_dir = exe_dir_matches_absolute_waylode_bin_dir(exe, waylode_bin_dir);
        let has_companions = dir_has_colocated_suite_companions(exe);
        if in_usr_local_bin || in_opt || in_home_local_bin || in_waylode_bin_dir || has_companions {
            return "linux_headless_suite";
        }
    }
    "unknown"
}

/// Pure, testable Linux install-method classifier.
///
/// Delegates to [`detect_linux_install_method_with_bin_dir`], consulting
/// `WAYLODE_BIN_DIR` from the process environment (ignoring relative paths).
pub fn detect_linux_install_method_with(
    appimage_env: Option<&str>,
    deb_list_exists: bool,
    rpm_db_exists: bool,
    rpm_owns_waylode: bool,
    exe_path: Option<&Path>,
    home_dir: Option<&Path>,
) -> &'static str {
    let waylode_bin_dir = std::env::var_os(crate::tool_install::companion::WAYLODE_BIN_DIR_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    detect_linux_install_method_with_bin_dir(
        appimage_env,
        deb_list_exists,
        rpm_db_exists,
        rpm_owns_waylode,
        exe_path,
        home_dir,
        waylode_bin_dir.as_deref(),
    )
}

#[cfg(target_os = "linux")]
fn rpm_owns_waylode_binary(exe_path: Option<&Path>) -> bool {
    let Some(exe) = exe_path.and_then(|p| p.to_str()) else {
        return false;
    };
    let Ok(out) = crate::engine::process::capture_command(
        "rpm",
        &["-qf", "--qf", "%{NAME}\n", exe],
        None,
        Duration::from_secs(2),
        &[("LC_ALL", "C")],
    ) else {
        return false;
    };
    if !out.success {
        return false;
    }
    out.stdout_text().lines().any(|line| {
        let pkg = line.trim().to_ascii_lowercase();
        pkg == "waylode" || pkg.starts_with("waylode-")
    })
}

/// Detects the current host installation method for UI guidance and swap gating.
pub fn detect_install_method() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        if std::env::current_exe()
            .ok()
            .and_then(|p| p.to_str().map(|s| s.contains("AppTranslocation")))
            .unwrap_or(false)
        {
            return "macos_translocated";
        }
        "macos_app"
    }
    #[cfg(target_os = "windows")]
    {
        "windows_installer"
    }
    #[cfg(target_os = "linux")]
    {
        let appimage_env = std::env::var("APPIMAGE").ok();
        let deb_list_exists = Path::new("/var/lib/dpkg/info/waylode.list").exists();
        let rpm_db_exists =
            Path::new("/var/lib/rpm").exists() || Path::new("/usr/lib/sysimage/rpm").exists();
        let exe_path = std::env::current_exe().ok();
        let rpm_owns_waylode = if rpm_db_exists
            && !deb_list_exists
            && appimage_env.as_deref().is_none_or(str::is_empty)
        {
            rpm_owns_waylode_binary(exe_path.as_deref())
        } else {
            false
        };
        let home_dir = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let waylode_bin_dir = std::env::var_os(crate::tool_install::companion::WAYLODE_BIN_DIR_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        detect_linux_install_method_with_bin_dir(
            appimage_env.as_deref(),
            deb_list_exists,
            rpm_db_exists,
            rpm_owns_waylode,
            exe_path.as_deref(),
            home_dir.as_deref(),
            waylode_bin_dir.as_deref(),
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        "unknown"
    }
}

fn decision_to_update_check(
    channel: ReleaseChannel,
    decision: ChannelUpdateDecision,
) -> UpdateCheck {
    let checksums_url = if decision.offer_update {
        let tag = if decision.validated.version.contains("-labs.") {
            format!("labs-{}", decision.validated.version)
        } else if let Some((_, date)) = decision.validated.version.split_once("-nightly.") {
            format!("nightly-{date}")
        } else {
            format!("v{}", decision.validated.version)
        };
        Some(format!(
            "{}/releases/download/{tag}/Waylode_{}_SHA256SUMS.txt",
            REPOSITORY_URL.trim_end_matches(".git"),
            decision.validated.version
        ))
    } else {
        None
    };

    UpdateCheck {
        current_version: CURRENT_VERSION.to_string(),
        latest_version: decision.validated.version,
        update_available: decision.offer_update,
        release_url: decision.notes_url,
        checked: true,
        error: None,
        channel: channel.as_str().to_string(),
        arch: std::env::consts::ARCH.to_string(),
        install_method: detect_install_method().to_string(),
        recommended_asset: if decision.offer_update {
            Some(decision.installer_file)
        } else {
            None
        },
        checksums_url,
    }
}

/// Queries the Waylode entitlement broker (`GET /v1/entitlement`) with the
/// configured Bearer session token and maps the server-verified response to
/// [`LabsEntitlementState`]. Fails closed to `NotEntitled` on transport or
/// authentication errors and preserves explicit `Revoked` directives.
pub async fn query_broker_entitlement(broker: &UpdaterBrokerConfig) -> LabsEntitlementState {
    let endpoint = format!("{}/v1/entitlement", broker.base_url.trim_end_matches('/'));
    if let Err(err) = validate_https_url(&endpoint) {
        return LabsEntitlementState::NotEntitled {
            reason: format!("invalid entitlement broker URL: {err}"),
        };
    }
    let client = match updater_http_client(MANIFEST_FETCH_TIMEOUT) {
        Ok(c) => c,
        Err(err) => {
            return LabsEntitlementState::NotEntitled {
                reason: format!("entitlement broker HTTP client unavailable: {err}"),
            };
        }
    };
    let response = match client
        .get(&endpoint)
        .bearer_auth(&broker.bearer_token)
        .header("Accept", "application/json")
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(err) => {
            return LabsEntitlementState::NotEntitled {
                reason: format!("entitlement broker request failed: {err}"),
            };
        }
    };
    let status = response.status();
    let header_revoked = response
        .headers()
        .get("X-Waylode-Entitlement")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("revoked"));
    let body = response.text().await.unwrap_or_default();
    parse_broker_entitlement_response(status.as_u16(), header_revoked, &body)
}

/// Parses an entitlement broker HTTP response into [`LabsEntitlementState`].
pub fn parse_broker_entitlement_response(
    status_code: u16,
    header_revoked: bool,
    body: &str,
) -> LabsEntitlementState {
    if let Ok(parsed) = serde_json::from_str::<LabsEntitlementState>(body) {
        match (&parsed, status_code) {
            (LabsEntitlementState::Entitled { .. }, 200..=299) => return parsed,
            (LabsEntitlementState::Revoked { .. }, _) => return parsed,
            (LabsEntitlementState::NotEntitled { .. }, _) if !header_revoked => return parsed,
            _ => {}
        }
    }
    if header_revoked {
        return LabsEntitlementState::Revoked {
            reason: "Waylode Labs entitlement has been revoked".to_string(),
        };
    }
    if status_code == 401 {
        return LabsEntitlementState::NotEntitled {
            reason: "Account session is invalid or expired".to_string(),
        };
    }
    LabsEntitlementState::NotEntitled {
        reason: format!("entitlement broker refused request with HTTP {status_code}"),
    }
}

/// Fetches and verifies the signed channel manifest over `rustls`-backed HTTPS.
/// OSS channels (`oss-stable`, `oss-beta`) always query public
/// `bharathvbcr/WayLode` without auth headers. Labs channels (`labs-stable`,
/// `labs-beta`) query the authenticated entitlement broker when configured,
/// while still verifying the original CI-produced Ed25519 minisign signature
/// and SHA-256 hash against the compiled dual-key keyring.
pub async fn check_channel_manifest_with_broker_async(
    current_channel: ReleaseChannel,
    requested_channel: ReleaseChannel,
    manual: bool,
    entitlement: &LabsEntitlementState,
    downgrade_policy: DowngradePolicy,
    broker: Option<&UpdaterBrokerConfig>,
) -> UpdateCheck {
    check_channel_manifest_under_policy_async(
        &load_enterprise_policy(),
        current_channel,
        requested_channel,
        manual,
        entitlement,
        downgrade_policy,
        broker,
    )
    .await
}

/// [`check_channel_manifest_with_broker_async`] under a policy the caller has
/// already read, so one check never acts on two readings of it.
pub async fn check_channel_manifest_under_policy_async(
    policy_outcome: &PolicyLoadOutcome,
    current_channel: ReleaseChannel,
    requested_channel: ReleaseChannel,
    manual: bool,
    entitlement: &LabsEntitlementState,
    downgrade_policy: DowngradePolicy,
    broker: Option<&UpdaterBrokerConfig>,
) -> UpdateCheck {
    check_channel_manifest_under_policy_with_target_async(
        policy_outcome,
        current_channel,
        requested_channel,
        manual,
        entitlement,
        downgrade_policy,
        broker,
    )
    .await
    .0
}

/// [`check_channel_manifest_under_policy_async`], also returning the
/// cryptographically verified [`VerifiedUpdaterTarget`] (when an update is
/// offered) and whether the transition is a cross-track downgrade.
pub async fn check_channel_manifest_under_policy_with_target_async(
    policy_outcome: &PolicyLoadOutcome,
    current_channel: ReleaseChannel,
    requested_channel: ReleaseChannel,
    manual: bool,
    entitlement: &LabsEntitlementState,
    downgrade_policy: DowngradePolicy,
    broker: Option<&UpdaterBrokerConfig>,
) -> (UpdateCheck, Option<VerifiedUpdaterTarget>, bool) {
    if let Some(err) = updates_disabled_by_policy(policy_outcome) {
        return (
            UpdateCheck::failed_on(requested_channel, err.to_string()),
            None,
            false,
        );
    }
    let custom_base = policy_outcome
        .loaded()
        .and_then(|policy| policy.custom_update_base_url.as_deref());

    let effective_channel = match policy_outcome {
        PolicyLoadOutcome::Loaded { policy, .. } => policy
            .pinned_channel
            .as_deref()
            .and_then(|raw| ReleaseChannel::parse(raw).ok())
            .unwrap_or(requested_channel),
        _ => requested_channel,
    };

    if let Err(err) = enforce_channel_entitlement(effective_channel, entitlement, now_unix_secs()) {
        return (
            UpdateCheck::failed_on(effective_channel, err.to_string()),
            None,
            false,
        );
    }

    let keyring = match compiled_updater_keyring() {
        Ok(k) => k,
        Err(err) => {
            return (
                UpdateCheck::failed_on(effective_channel, err.to_string()),
                None,
                false,
            )
        }
    };

    let use_broker = effective_channel.requires_labs_entitlement() && custom_base.is_none();
    let broker_origin = broker.map(|b| b.base_url.as_str());
    let manifest_url = if use_broker {
        if let Some(cfg) = broker {
            format!(
                "{}/v1/updates/channels/{}.json",
                cfg.base_url.trim_end_matches('/'),
                effective_channel.as_str()
            )
        } else {
            effective_channel.manifest_url(custom_base)
        }
    } else {
        effective_channel.manifest_url(custom_base)
    };

    if let Err(err) =
        validate_updater_url(&manifest_url, effective_channel, custom_base, broker_origin)
    {
        return (
            UpdateCheck::failed_on(effective_channel, err.to_string()),
            None,
            false,
        );
    }

    let client = match updater_http_client(MANIFEST_FETCH_TIMEOUT) {
        Ok(c) => c,
        Err(err) => {
            return (
                UpdateCheck::failed_on(effective_channel, err.to_string()),
                None,
                false,
            )
        }
    };

    let mut request = client.get(&manifest_url);
    if use_broker {
        if let Some(cfg) = broker {
            request = request.bearer_auth(&cfg.bearer_token);
        }
    }

    let response = match request.send().await {
        Ok(resp) => resp,
        Err(err) => {
            return (
                UpdateCheck::failed_on(effective_channel, err.to_string()),
                None,
                false,
            )
        }
    };

    if response.status().as_u16() == 404 {
        return (map_manifest_http_404(effective_channel), None, false);
    }
    if response.status().as_u16() == 403 && use_broker {
        let header_revoked = response
            .headers()
            .get("X-Waylode-Entitlement")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("revoked"));
        let err_body = response.text().await.unwrap_or_default();
        let state = parse_broker_entitlement_response(403, header_revoked, &err_body);
        return (
            UpdateCheck::failed_on(
                effective_channel,
                UpdaterError::EntitlementRequired {
                    channel: effective_channel,
                    reason: match state {
                        LabsEntitlementState::Revoked { reason } => format!("revoked: {reason}"),
                        LabsEntitlementState::NotEntitled { reason } => reason,
                        LabsEntitlementState::Entitled { .. } => {
                            "entitlement denied by broker".to_string()
                        }
                    },
                }
                .to_string(),
            ),
            None,
            false,
        );
    }
    if !response.status().is_success() {
        return (
            UpdateCheck::failed_on(
                effective_channel,
                format!(
                    "channel manifest request failed with HTTP {}",
                    response.status()
                ),
            ),
            None,
            false,
        );
    }

    let body = match response.text().await {
        Ok(text) => text,
        Err(err) => {
            return (
                UpdateCheck::failed_on(effective_channel, err.to_string()),
                None,
                false,
            )
        }
    };

    let mode = if manual {
        ChannelCheckMode::Manual
    } else {
        ChannelCheckMode::Automatic
    };
    let install_id = local_install_id();
    let install_kind = InstallKind::from_install_method(detect_install_method());
    let target_platform = if install_kind == InstallKind::LinuxHeadlessSuite {
        serde_json::from_str::<ChannelManifest>(&body)
            .ok()
            .and_then(|m| {
                resolve_headless_suite_target_key(&m, std::env::consts::ARCH).map(str::to_string)
            })
            .unwrap_or_else(|| current_updater_target().to_string())
    } else {
        current_updater_target().to_string()
    };
    match evaluate_channel_manifest_with_keyring_and_broker(
        &body,
        CURRENT_VERSION,
        current_channel,
        effective_channel,
        &target_platform,
        &keyring,
        &install_id,
        mode,
        policy_outcome,
        entitlement,
        downgrade_policy,
        broker_origin,
    ) {
        Ok(mut decision) => {
            if install_kind == InstallKind::LinuxHeadlessSuite
                && decision.offer_update
                && decision.validated.sha256.is_empty()
            {
                let expected_asset = headless_suite_archive_name(
                    &decision.validated.version,
                    std::env::consts::ARCH,
                )
                .unwrap_or_else(|| decision.installer_file.clone());
                match fetch_and_verify_headless_suite_asset_async(
                    &decision.validated.version,
                    std::env::consts::ARCH,
                    effective_channel,
                    custom_base,
                    broker,
                )
                .await
                {
                    Ok(asset) => {
                        decision.installer_file = asset.name;
                        decision.validated.url = asset.url;
                        decision.validated.sha256 = asset.sha256;
                    }
                    Err(err) => {
                        let check = UpdateCheck {
                            current_version: CURRENT_VERSION.to_string(),
                            latest_version: decision.validated.version,
                            update_available: false,
                            release_url: decision.notes_url.clone(),
                            checked: false,
                            error: Some(format!(
                                "{err}; download {expected_asset} manually from {}",
                                decision.notes_url
                            )),
                            channel: effective_channel.as_str().to_string(),
                            arch: std::env::consts::ARCH.to_string(),
                            install_method: detect_install_method().to_string(),
                            recommended_asset: Some(expected_asset),
                            checksums_url: None,
                        };
                        return (check, None, false);
                    }
                }
            }
            let target = decision.verified_target.take();
            let is_downgrade = decision.is_downgrade;
            (
                decision_to_update_check(effective_channel, decision),
                target,
                is_downgrade,
            )
        }
        Err(err) => (
            UpdateCheck::failed_on(effective_channel, err.to_string()),
            None,
            false,
        ),
    }
}

/// Fetches and verifies the signed channel manifest over `rustls`-backed HTTPS
/// without sending user tokens, repository paths, or hardware telemetry.
/// Enforces Labs entitlement gating BEFORE making any network request.
pub async fn check_channel_manifest_with_options_async(
    current_channel: ReleaseChannel,
    requested_channel: ReleaseChannel,
    manual: bool,
    entitlement: &LabsEntitlementState,
    downgrade_policy: DowngradePolicy,
) -> UpdateCheck {
    check_channel_manifest_with_broker_async(
        current_channel,
        requested_channel,
        manual,
        entitlement,
        downgrade_policy,
        None,
    )
    .await
}

/// Fetches and verifies the signed channel manifest over `rustls`-backed HTTPS.
pub async fn check_channel_manifest_async(
    requested_channel: ReleaseChannel,
    manual: bool,
) -> UpdateCheck {
    let current_channel = load_channel().unwrap_or(ReleaseChannel::OssStable);
    let entitlement = if requested_channel.requires_labs_entitlement() {
        LabsEntitlementState::NotEntitled {
            reason: "Labs channel requires an explicit verified account entitlement".to_string(),
        }
    } else {
        LabsEntitlementState::NotEntitled {
            reason: "OSS channel does not require Labs entitlement".to_string(),
        }
    };
    check_channel_manifest_with_options_async(
        current_channel,
        requested_channel,
        manual,
        &entitlement,
        DowngradePolicy::Disallow,
    )
    .await
}

/// Synchronous entry point for non-Tauri callers; delegates to the custom Rust
/// signed channel manifest checker.
pub fn check_for_update_with_options(channel: ReleaseChannel, manual: bool) -> UpdateCheck {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt.block_on(check_channel_manifest_async(channel, manual)),
        Err(err) => UpdateCheck::failed_on(
            channel,
            format!("failed to initialize async runtime for update check: {err}"),
        ),
    }
}

// ---------------------------------------------------------------------------
// Private staging, disk-space pre-check, SHA-256 + minisign verification
// ---------------------------------------------------------------------------

/// Queries available free bytes on the filesystem containing `path`.
pub fn available_disk_space_bytes(path: &Path) -> Result<u64, UpdaterError> {
    let probe = if path.exists() {
        path
    } else {
        path.parent().unwrap_or(Path::new("/"))
    };
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c_path = CString::new(probe.as_os_str().as_bytes())
            .map_err(|_| UpdaterError::StagingIo("path contains NUL byte".to_string()))?;
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
        if rc != 0 {
            return Err(UpdaterError::StagingIo(format!(
                "statvfs failed for '{}': {}",
                probe.display(),
                std::io::Error::last_os_error()
            )));
        }
        let block_size = if stat.f_frsize > 0 {
            stat.f_frsize as u64
        } else {
            stat.f_bsize as u64
        };
        Ok((stat.f_bavail as u64).saturating_mul(block_size))
    }
    #[cfg(not(unix))]
    {
        let _ = probe;
        Ok(u64::MAX)
    }
}

/// Verifies sufficient disk space exists before writing a staged payload.
pub fn check_disk_space(
    staging_dir: &Path,
    payload_bytes: u64,
    available_override: Option<u64>,
) -> Result<(), UpdaterError> {
    let required = payload_bytes
        .saturating_mul(2)
        .saturating_add(MIN_DISK_HEADROOM_BYTES);
    let available = match available_override {
        Some(v) => v,
        None => available_disk_space_bytes(staging_dir)?,
    };
    if available < required {
        return Err(UpdaterError::InsufficientDiskSpace {
            required,
            available,
        });
    }
    Ok(())
}

/// Verifies and privately stages an update payload against `keyring` (`0700`
/// dir, `0600` files, `O_NOFOLLOW`, disk-space pre-check, SHA-256 + minisign
/// Ed25519 signature). Never writes a staged artifact if verification fails.
#[allow(clippy::too_many_arguments)]
pub fn stage_verified_payload_with_keyring_and_space_check(
    staging_dir: &Path,
    target: &VerifiedUpdaterTarget,
    payload_bytes: &[u8],
    keyring: &UpdaterKeyring,
    entitlement: &LabsEntitlementState,
    is_downgrade: bool,
    available_space_override: Option<u64>,
) -> Result<StagedUpdate, UpdaterError> {
    enforce_channel_entitlement(target.channel, entitlement, now_unix_secs())?;

    let size = payload_bytes.len() as u64;
    if size > MAX_PAYLOAD_BYTES {
        return Err(UpdaterError::PayloadTooLarge {
            size,
            max: MAX_PAYLOAD_BYTES,
        });
    }

    ensure_private_staging_dir(staging_dir)?;
    check_disk_space(staging_dir, size, available_space_override)?;

    // 1. Verify SHA-256 digest before writing anything to disk.
    let expected_sha = target.sha256.trim().to_ascii_lowercase();
    if expected_sha.len() != 64 || !expected_sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(UpdaterError::InvalidSha256(target.sha256.clone()));
    }
    let actual_sha = sha256_hex(payload_bytes);
    if actual_sha != expected_sha {
        return Err(UpdaterError::PayloadDigestMismatch {
            expected: expected_sha,
            actual: actual_sha,
        });
    }

    // 2. Verify minisign Ed25519 signature over the exact payload bytes against the keyring.
    verify_minisign_signature_with_keyring(
        keyring,
        &target.signature,
        payload_bytes,
        &target.file_name,
        &target.version,
    )?;

    // 3. Reject path traversal in file_name and write atomically with 0600 + O_NOFOLLOW.
    let safe_name = Path::new(&target.file_name)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| {
            !n.is_empty() && *n == target.file_name && !n.contains('/') && !n.contains('\\')
        })
        .ok_or_else(|| {
            UpdaterError::StagingIo(format!("invalid staged file name '{}'", target.file_name))
        })?;
    let staged_path = staging_dir.join(safe_name);
    write_private_atomic(&staged_path, payload_bytes)?;

    let staged = StagedUpdate {
        version: target.version.clone(),
        channel: target.channel,
        platform: target.platform.clone(),
        file_name: safe_name.to_string(),
        sha256: actual_sha,
        signature: target.signature.clone(),
        staged_path,
        size_bytes: size,
        staged_at_unix: now_unix_secs(),
        is_downgrade,
    };

    let meta_path = staging_dir.join(STAGED_UPDATE_META_FILE);
    let meta_json = serde_json::to_string_pretty(&staged)
        .map_err(|e| UpdaterError::StagingIo(e.to_string()))?;
    write_private_atomic(&meta_path, format!("{meta_json}\n").as_bytes())?;

    Ok(staged)
}

/// Verifies and privately stages an update payload (`0700` dir, `0600` files,
/// `O_NOFOLLOW`, disk-space pre-check, SHA-256 + minisign Ed25519 signature).
/// Never writes a staged artifact if verification fails.
#[allow(clippy::too_many_arguments)]
pub fn stage_verified_payload_with_space_check(
    staging_dir: &Path,
    target: &VerifiedUpdaterTarget,
    payload_bytes: &[u8],
    encoded_pubkey: &str,
    entitlement: &LabsEntitlementState,
    is_downgrade: bool,
    available_space_override: Option<u64>,
) -> Result<StagedUpdate, UpdaterError> {
    let keyring = UpdaterKeyring::from_verification_key(encoded_pubkey);
    stage_verified_payload_with_keyring_and_space_check(
        staging_dir,
        target,
        payload_bytes,
        &keyring,
        entitlement,
        is_downgrade,
        available_space_override,
    )
}

/// Verifies and privately stages an update payload using live OS disk-space check.
pub fn stage_verified_payload(
    staging_dir: &Path,
    target: &VerifiedUpdaterTarget,
    payload_bytes: &[u8],
    encoded_pubkey: &str,
    entitlement: &LabsEntitlementState,
    is_downgrade: bool,
) -> Result<StagedUpdate, UpdaterError> {
    stage_verified_payload_with_space_check(
        staging_dir,
        target,
        payload_bytes,
        encoded_pubkey,
        entitlement,
        is_downgrade,
        None,
    )
}

/// Verifies and privately stages an update payload against any key in
/// `keyring` (`active` or `next` rotation key).
pub fn stage_verified_payload_with_keyring(
    staging_dir: &Path,
    target: &VerifiedUpdaterTarget,
    payload_bytes: &[u8],
    keyring: &UpdaterKeyring,
    entitlement: &LabsEntitlementState,
    is_downgrade: bool,
    available_bytes_override: Option<u64>,
) -> Result<StagedUpdate, UpdaterError> {
    verify_minisign_signature_with_keyring(
        keyring,
        &target.signature,
        payload_bytes,
        &target.file_name,
        &target.version,
    )?;
    let verified_key = keyring
        .keys()
        .into_iter()
        .find(|k| {
            verify_minisign_signature(
                k,
                &target.signature,
                payload_bytes,
                &target.file_name,
                &target.version,
            )
            .is_ok()
        })
        .unwrap_or(keyring.active.as_str());
    stage_verified_payload_with_space_check(
        staging_dir,
        target,
        payload_bytes,
        verified_key,
        entitlement,
        is_downgrade,
        available_bytes_override,
    )
}

/// Loads the currently staged update metadata from `staging_dir`, if present.
pub fn load_staged_update(staging_dir: &Path) -> Result<Option<StagedUpdate>, UpdaterError> {
    let meta_path = staging_dir.join(STAGED_UPDATE_META_FILE);
    if !meta_path.exists() && std::fs::symlink_metadata(&meta_path).is_err() {
        return Ok(None);
    }
    let raw = read_regular_file_string(&meta_path)?;
    let staged: StagedUpdate = serde_json::from_str(&raw)
        .map_err(|e| UpdaterError::StagingIo(format!("malformed staged-update.json: {e}")))?;
    Ok(Some(staged))
}

/// Streams a verified target over `rustls`-backed HTTPS in bounded chunks,
/// enforces enterprise policy and Labs entitlement gating, verifies both
/// SHA-256 and minisign signature against `keyring` before writing to the
/// staged directory, and stages the payload privately.
pub async fn download_and_stage_update_with_keyring(
    staging_dir: &Path,
    target: &VerifiedUpdaterTarget,
    keyring: &UpdaterKeyring,
    outcome: &PolicyLoadOutcome,
    entitlement: &LabsEntitlementState,
    is_downgrade: bool,
) -> Result<StagedUpdate, UpdaterError> {
    let required_base = match outcome {
        PolicyLoadOutcome::Rejected { reason, .. } => {
            return Err(UpdaterError::UpdatesDisabledByPolicy(reason.clone()));
        }
        PolicyLoadOutcome::Loaded { policy, path } => {
            if policy.updates_disabled == Some(true) {
                return Err(UpdaterError::UpdatesDisabledByPolicy(format!(
                    "updates_disabled is true in '{}'",
                    path.display()
                )));
            }
            policy.custom_update_base_url.as_deref()
        }
        PolicyLoadOutcome::Absent => None,
    };

    enforce_channel_entitlement(target.channel, entitlement, now_unix_secs())?;
    let url = validate_updater_url(
        &target.url,
        target.channel,
        required_base,
        configured_broker_origin().as_deref(),
    )?;

    let client = updater_http_client(PAYLOAD_DOWNLOAD_TIMEOUT)?;
    let mut resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| UpdaterError::Network(format!("payload download failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(UpdaterError::Network(format!(
            "payload download returned HTTP {}",
            resp.status()
        )));
    }
    if let Some(len) = resp.content_length() {
        if len > MAX_PAYLOAD_BYTES {
            return Err(UpdaterError::PayloadTooLarge {
                size: len,
                max: MAX_PAYLOAD_BYTES,
            });
        }
        ensure_private_staging_dir(staging_dir)?;
        check_disk_space(staging_dir, len, None)?;
    }

    let mut buffer = Vec::new();
    let mut hasher = Sha256::new();
    let mut total_bytes: u64 = 0;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| UpdaterError::Network(format!("failed to stream payload chunk: {e}")))?
    {
        total_bytes = total_bytes.saturating_add(chunk.len() as u64);
        if total_bytes > MAX_PAYLOAD_BYTES {
            return Err(UpdaterError::PayloadTooLarge {
                size: total_bytes,
                max: MAX_PAYLOAD_BYTES,
            });
        }
        hasher.update(&chunk);
        buffer.extend_from_slice(&chunk);
    }

    // Verify incremental SHA-256 and minisign signature before touching disk.
    let expected_sha = target.sha256.trim().to_ascii_lowercase();
    if expected_sha.len() != 64 || !expected_sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(UpdaterError::InvalidSha256(target.sha256.clone()));
    }
    let streamed_sha: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if streamed_sha != expected_sha {
        return Err(UpdaterError::PayloadDigestMismatch {
            expected: expected_sha,
            actual: streamed_sha,
        });
    }
    verify_minisign_signature_with_keyring(
        keyring,
        &target.signature,
        &buffer,
        &target.file_name,
        &target.version,
    )?;

    // Delegate staging write using the matching key from the keyring.
    let verified_key = keyring
        .keys()
        .into_iter()
        .find(|k| {
            verify_minisign_signature(
                k,
                &target.signature,
                &buffer,
                &target.file_name,
                &target.version,
            )
            .is_ok()
        })
        .unwrap_or(keyring.active.as_str());

    stage_verified_payload(
        staging_dir,
        target,
        &buffer,
        verified_key,
        entitlement,
        is_downgrade,
    )
}

/// Downloads a verified target over `rustls`-backed HTTPS, enforces enterprise
/// policy and Labs entitlement gating, verifies SHA-256 + minisign signature,
/// and stages the payload privately.
pub async fn download_and_stage_update(
    staging_dir: &Path,
    target: &VerifiedUpdaterTarget,
    encoded_pubkey: &str,
    outcome: &PolicyLoadOutcome,
    entitlement: &LabsEntitlementState,
    is_downgrade: bool,
) -> Result<StagedUpdate, UpdaterError> {
    let keyring = UpdaterKeyring::from_verification_key(encoded_pubkey);
    download_and_stage_update_with_keyring(
        staging_dir,
        target,
        &keyring,
        outcome,
        entitlement,
        is_downgrade,
    )
    .await
}

// ---------------------------------------------------------------------------
// Platform-specific atomic swap helpers & automatic rollback
// ---------------------------------------------------------------------------

/// Loads the last swap journal from `staging_dir`, if present.
pub fn load_swap_journal(staging_dir: &Path) -> Result<Option<SwapJournal>, UpdaterError> {
    let path = staging_dir.join(SWAP_JOURNAL_FILE);
    if !path.exists() && std::fs::symlink_metadata(&path).is_err() {
        return Ok(None);
    }
    let raw = read_regular_file_string(&path)?;
    let journal: SwapJournal = serde_json::from_str(&raw)
        .map_err(|e| UpdaterError::SwapIo(format!("malformed swap-state.json: {e}")))?;
    Ok(Some(journal))
}

fn write_swap_journal(staging_dir: &Path, journal: &SwapJournal) -> Result<(), UpdaterError> {
    let path = staging_dir.join(SWAP_JOURNAL_FILE);
    let json =
        serde_json::to_string_pretty(journal).map_err(|e| UpdaterError::SwapIo(e.to_string()))?;
    write_private_atomic(&path, format!("{json}\n").as_bytes())
}

fn remove_path_if_exists(path: &Path) -> Result<(), UpdaterError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => if meta.file_type().is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        }
        .map_err(|e| UpdaterError::SwapIo(format!("failed to remove '{}': {e}", path.display()))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(UpdaterError::SwapIo(format!(
            "failed to stat '{}': {err}",
            path.display()
        ))),
    }
}

fn rollback_filesystem_swap(install_target: &Path, backup_path: &Path) -> Result<(), UpdaterError> {
    refuse_if_symlink(install_target)?;
    refuse_if_symlink(backup_path)?;
    if !backup_path.exists() {
        return Err(UpdaterError::SwapIo(format!(
            "rollback backup '{}' does not exist",
            backup_path.display()
        )));
    }
    remove_path_if_exists(install_target)?;
    std::fs::rename(backup_path, install_target).map_err(|e| {
        UpdaterError::SwapIo(format!(
            "rollback rename '{}' -> '{}' failed: {e}",
            backup_path.display(),
            install_target.display()
        ))
    })?;
    Ok(())
}

fn parse_tar_octal(field: &[u8]) -> Result<u64, UpdaterError> {
    let trimmed = field
        .iter()
        .copied()
        .take_while(|&b| b != 0)
        .collect::<Vec<u8>>();
    let s = std::str::from_utf8(&trimmed)
        .map_err(|_| UpdaterError::StagingIo("non-UTF-8 octal field in tar header".to_string()))?
        .trim();
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(s, 8)
        .map_err(|e| UpdaterError::StagingIo(format!("invalid octal field '{s}' in tar: {e}")))
}

fn parse_tar_cstr(field: &[u8]) -> Result<String, UpdaterError> {
    let bytes: Vec<u8> = field.iter().copied().take_while(|&b| b != 0).collect();
    String::from_utf8(bytes)
        .map_err(|_| UpdaterError::StagingIo("non-UTF-8 path in tar header".to_string()))
}

fn parse_pax_path(data: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(data).ok()?;
    let mut rest = text;
    while !rest.is_empty() {
        let space_idx = rest.find(' ')?;
        let len: usize = rest[..space_idx].parse().ok()?;
        if len == 0 || len > rest.len() {
            break;
        }
        let record = &rest[space_idx + 1..len];
        let record = record.strip_suffix('\n').unwrap_or(record);
        if let Some(path) = record.strip_prefix("path=") {
            return Some(path.to_string());
        }
        rest = &rest[len..];
    }
    None
}

fn validate_suite_archive_entry_name(raw_path: &str) -> Result<String, UpdaterError> {
    if raw_path.is_empty()
        || raw_path.starts_with('/')
        || raw_path.starts_with('\\')
        || raw_path.contains('\\')
        || raw_path.contains('\0')
    {
        return Err(UpdaterError::StagingIo(format!(
            "refusing unsafe archive entry path '{raw_path}'"
        )));
    }
    let mut clean_parts: Vec<&str> = Vec::new();
    for part in raw_path.split('/') {
        match part {
            "" | "." => continue,
            ".." => {
                return Err(UpdaterError::StagingIo(format!(
                    "refusing path traversal entry '{raw_path}' in suite archive"
                )));
            }
            seg => clean_parts.push(seg),
        }
    }
    let file_name = *clean_parts
        .last()
        .ok_or_else(|| UpdaterError::StagingIo(format!("empty archive entry path '{raw_path}'")))?;
    if file_name.starts_with('.') {
        return Err(UpdaterError::StagingIo(format!(
            "refusing hidden archive entry '{raw_path}'"
        )));
    }
    Ok(file_name.to_string())
}

/// Safely extracts a `.tar.gz` suite archive in pure Rust (zero external shell
/// dependencies), rejecting path traversal (`..`), absolute paths, symlinks,
/// hardlinks, device nodes, and duplicate binary names. Extracted binaries are
/// written into `dest_dir` with `0755` permissions on Unix.
pub fn extract_suite_tar_gz_safe(
    archive_bytes: &[u8],
    dest_dir: &Path,
) -> Result<Vec<String>, UpdaterError> {
    refuse_if_symlink(dest_dir)?;
    std::fs::create_dir_all(dest_dir).map_err(|e| {
        UpdaterError::SwapIo(format!(
            "failed to create suite staging dir '{}': {e}",
            dest_dir.display()
        ))
    })?;

    let mut decoder = flate2::read::GzDecoder::new(archive_bytes);
    let mut tar_bytes = Vec::new();
    decoder
        .by_ref()
        .take(MAX_PAYLOAD_BYTES.saturating_add(1))
        .read_to_end(&mut tar_bytes)
        .map_err(|e| UpdaterError::StagingIo(format!("failed to decompress suite .tar.gz: {e}")))?;
    if tar_bytes.len() as u64 > MAX_PAYLOAD_BYTES {
        return Err(UpdaterError::PayloadTooLarge {
            size: tar_bytes.len() as u64,
            max: MAX_PAYLOAD_BYTES,
        });
    }

    let mut offset = 0usize;
    let mut pending_pax_path: Option<String> = None;
    let mut pending_gnu_longname: Option<String> = None;
    let mut extracted = Vec::new();
    let mut seen = std::collections::BTreeSet::new();

    while offset + 512 <= tar_bytes.len() {
        let header = &tar_bytes[offset..offset + 512];
        offset += 512;
        if header.iter().all(|&b| b == 0) {
            break;
        }

        let size = parse_tar_octal(&header[124..136])? as usize;
        let typeflag = header[156];
        let padded_size = size.div_ceil(512).saturating_mul(512);
        if offset.saturating_add(padded_size) > tar_bytes.len() {
            return Err(UpdaterError::StagingIo(
                "truncated tar entry in suite archive".to_string(),
            ));
        }
        let data = &tar_bytes[offset..offset + size];
        offset += padded_size;

        match typeflag {
            b'x' => {
                pending_pax_path = parse_pax_path(data);
                continue;
            }
            b'g' => {
                continue;
            }
            b'L' => {
                let name = parse_tar_cstr(data)?;
                pending_gnu_longname = Some(name);
                continue;
            }
            b'1' | b'2' => {
                let raw_name = pending_pax_path
                    .take()
                    .or_else(|| pending_gnu_longname.take())
                    .unwrap_or_else(|| parse_tar_cstr(&header[0..100]).unwrap_or_default());
                return Err(UpdaterError::SymlinkRefused(format!(
                    "suite archive contains link entry '{raw_name}'"
                )));
            }
            b'5' => {
                let raw_name = pending_pax_path
                    .take()
                    .or_else(|| pending_gnu_longname.take())
                    .unwrap_or_else(|| {
                        let name = parse_tar_cstr(&header[0..100]).unwrap_or_default();
                        let prefix = parse_tar_cstr(&header[345..500]).unwrap_or_default();
                        if prefix.is_empty() {
                            name
                        } else {
                            format!("{prefix}/{name}")
                        }
                    });
                if raw_name.starts_with('/') || raw_name.split('/').any(|p| p == "..") {
                    return Err(UpdaterError::StagingIo(format!(
                        "refusing unsafe directory entry '{raw_name}' in suite archive"
                    )));
                }
                continue;
            }
            b'0' | 0 => {
                let raw_name = pending_pax_path
                    .take()
                    .or_else(|| pending_gnu_longname.take())
                    .unwrap_or_else(|| {
                        let name = parse_tar_cstr(&header[0..100]).unwrap_or_default();
                        let prefix = parse_tar_cstr(&header[345..500]).unwrap_or_default();
                        if prefix.is_empty() {
                            name
                        } else {
                            format!("{prefix}/{name}")
                        }
                    });
                let bin_name = validate_suite_archive_entry_name(&raw_name)?;
                if !seen.insert(bin_name.clone()) {
                    return Err(UpdaterError::StagingIo(format!(
                        "duplicate binary '{bin_name}' in suite archive"
                    )));
                }
                let out_path = dest_dir.join(&bin_name);
                refuse_if_symlink(&out_path)?;
                std::fs::write(&out_path, data).map_err(|e| {
                    UpdaterError::SwapIo(format!(
                        "failed to stage suite binary '{}': {e}",
                        out_path.display()
                    ))
                })?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&out_path, std::fs::Permissions::from_mode(0o755))
                        .map_err(|e| {
                            UpdaterError::SwapIo(format!(
                                "failed to chmod 0755 suite binary '{}': {e}",
                                out_path.display()
                            ))
                        })?;
                }
                extracted.push(bin_name);
            }
            other => {
                return Err(UpdaterError::StagingIo(format!(
                    "refusing unsupported tar entry type '{}' in suite archive",
                    other as char
                )));
            }
        }
    }

    if extracted.is_empty() {
        return Err(UpdaterError::StagingIo(
            "suite archive contained no binaries".to_string(),
        ));
    }
    Ok(extracted)
}

fn rollback_suite_binaries(
    install_target: &Path,
    backup_dir: &Path,
    swapped: &[SuiteSwappedBinary],
) -> Result<(), UpdaterError> {
    refuse_if_symlink(install_target)?;
    refuse_if_symlink(backup_dir)?;
    for entry in swapped.iter().rev() {
        let target_bin = install_target.join(&entry.name);
        refuse_if_symlink(&target_bin)?;
        if entry.had_previous {
            let backup_bin = backup_dir.join(&entry.name);
            refuse_if_symlink(&backup_bin)?;
            if !backup_bin.exists() {
                return Err(UpdaterError::SwapIo(format!(
                    "rollback backup binary '{}' is missing",
                    backup_bin.display()
                )));
            }
            std::fs::rename(&backup_bin, &target_bin).map_err(|e| {
                UpdaterError::SwapIo(format!(
                    "failed to restore '{}' -> '{}': {e}",
                    backup_bin.display(),
                    target_bin.display()
                ))
            })?;
        } else {
            remove_path_if_exists(&target_bin)?;
        }
    }
    // The binaries are back by now, so this does not undo the rollback.
    if let Err(err) = restore_broker_pins(install_target, backup_dir) {
        log::error!(target: "updater", "the credential broker's pin manifest was not restored: {err}");
    }
    let _ = std::fs::remove_dir(backup_dir);
    Ok(())
}

/// The digests `waylode-cred-broker --pin-manifest` checks its clients against.
const BROKER_PIN_MANIFEST_FILE: &str = "cred-broker-pins.sha256";

/// Where `distribution/install.sh` and `scripts/cloud/bootstrap.sh` write the pin
/// manifest of the suite in `install_target`.
fn broker_pin_manifest_path(install_target: &Path) -> PathBuf {
    match install_target.parent() {
        Some(prefix) if install_target.file_name().is_some_and(|name| name == "bin") => prefix
            .join("share")
            .join("waylode")
            .join(BROKER_PIN_MANIFEST_FILE),
        _ => install_target.join(BROKER_PIN_MANIFEST_FILE),
    }
}

/// The program a `<64-hex-sha256>  <path>` line of a pin manifest names.
fn pinned_program(line: &str) -> Option<PathBuf> {
    let digest = line.get(..64)?;
    if !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let path = line[64..]
        .strip_prefix([' ', '\t'])?
        .trim_start_matches([' ', '\t'])
        .trim_end_matches(['\r', '\n']);
    std::fs::canonicalize(path.strip_prefix('*').unwrap_or(path)).ok()
}

/// Writes the digests of the binaries just swapped in into the pin manifest, if
/// this suite has one, and keeps the old manifest in `backup_dir`. Every other
/// line stays as it is. Returns whether the manifest changed.
fn update_broker_pins(
    install_target: &Path,
    backup_dir: &Path,
    swapped: &[SuiteSwappedBinary],
) -> Result<bool, UpdaterError> {
    let manifest_path = broker_pin_manifest_path(install_target);
    if !refuse_if_symlink(&manifest_path)? {
        return Ok(false);
    }
    let old = read_regular_file_string(&manifest_path)?;
    let canonical_target = std::fs::canonicalize(install_target).map_err(|e| {
        UpdaterError::SwapIo(format!(
            "cannot canonicalize '{}': {e}",
            install_target.display()
        ))
    })?;

    let mut new = String::with_capacity(old.len());
    for line in old.split_inclusive('\n') {
        let program = pinned_program(line).filter(|program| {
            swapped
                .iter()
                .any(|entry| *program == canonical_target.join(&entry.name))
        });
        match program {
            Some(program) => {
                new.push_str(&sha256_hex(&read_regular_file_bytes(&program)?));
                new.push_str(&line[64..]);
            }
            None => new.push_str(line),
        }
    }
    if new.eq_ignore_ascii_case(&old) {
        return Ok(false);
    }
    write_private_atomic(&backup_dir.join(BROKER_PIN_MANIFEST_FILE), old.as_bytes())?;
    replace_broker_pin_manifest(&manifest_path, &new)?;
    Ok(true)
}

/// Puts back the pin manifest [`update_broker_pins`] kept in `backup_dir`, if any.
fn restore_broker_pins(install_target: &Path, backup_dir: &Path) -> Result<(), UpdaterError> {
    let kept = backup_dir.join(BROKER_PIN_MANIFEST_FILE);
    if !refuse_if_symlink(&kept)? {
        return Ok(());
    }
    let old = read_regular_file_string(&kept)?;
    replace_broker_pin_manifest(&broker_pin_manifest_path(install_target), &old)?;
    remove_path_if_exists(&kept)
}

/// Replaces the manifest at `path` by rename and keeps its permissions. Not
/// [`write_private_atomic`], which would close the folder it is in, a shared one,
/// to everyone else.
fn replace_broker_pin_manifest(path: &Path, text: &str) -> Result<(), UpdaterError> {
    let tmp = path.with_file_name(format!(
        ".{BROKER_PIN_MANIFEST_FILE}.tmp.{}",
        std::process::id()
    ));
    remove_path_if_exists(&tmp)?;
    let replaced = std::fs::symlink_metadata(path).and_then(|meta| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.set_permissions(meta.permissions())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    });
    replaced.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        UpdaterError::SwapIo(format!("failed to replace '{}': {e}", path.display()))
    })
}

/// The folder the last update's previous binaries are in, beside the suite.
const SUITE_BACKUP_DIR: &str = ".waylode-suite-rollback";
/// What an earlier backup is renamed to while a later update is being checked.
const SUITE_KEPT_BACKUP_PREFIX: &str = ".waylode-suite-rollback.kept-";

/// Moves an existing backup aside instead of deleting it. An empty one holds
/// nothing and is removed.
fn keep_earlier_backup(install_target: &Path, backup_dir: &Path) -> Result<(), UpdaterError> {
    if std::fs::symlink_metadata(backup_dir).is_err() || std::fs::remove_dir(backup_dir).is_ok() {
        return Ok(());
    }
    let (now, pid) = (now_unix_secs(), std::process::id());
    let kept = (0..64u32)
        .map(|n| install_target.join(format!("{SUITE_KEPT_BACKUP_PREFIX}{now}-{pid}-{n}")))
        .find(|path| std::fs::symlink_metadata(path).is_err())
        .ok_or_else(|| {
            UpdaterError::SwapIo(format!(
                "no free name to keep the backup '{}' under",
                backup_dir.display()
            ))
        })?;
    std::fs::rename(backup_dir, &kept).map_err(|e| {
        UpdaterError::SwapIo(format!(
            "failed to keep the backup '{}' as '{}': {e}",
            backup_dir.display(),
            kept.display()
        ))
    })
}

/// Deletes the backups [`keep_earlier_backup`] set aside. Called only once the
/// new version passed its check; one that cannot be deleted is left and logged.
fn remove_kept_backups(install_target: &Path) {
    let entries = match std::fs::read_dir(install_target) {
        Ok(entries) => entries,
        Err(err) => {
            log::warn!(target: "updater", "earlier suite backups were not cleaned up: {err}");
            return;
        }
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(SUITE_KEPT_BACKUP_PREFIX) {
            continue;
        }
        if let Err(err) = remove_path_if_exists(&entry.path()) {
            log::warn!(target: "updater", "an earlier suite backup was left behind: {err}");
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_linux_headless_suite_swap<F>(
    staging_dir: &Path,
    staged: &StagedUpdate,
    staged_is_dir: bool,
    install_target: &Path,
    previous_version: &str,
    launch_health_check: F,
) -> Result<ApplySwapOutcome, UpdaterError>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    if install_target.exists() {
        let meta = std::fs::symlink_metadata(install_target).map_err(|e| {
            UpdaterError::SwapIo(format!(
                "cannot stat suite bin directory '{}': {e}",
                install_target.display()
            ))
        })?;
        if meta.file_type().is_symlink() {
            return Err(UpdaterError::SymlinkRefused(
                install_target.display().to_string(),
            ));
        }
        if !meta.file_type().is_dir() {
            return Err(UpdaterError::SwapIo(format!(
                "suite install target '{}' must be a directory",
                install_target.display()
            )));
        }
    } else {
        std::fs::create_dir_all(install_target).map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                UpdaterError::SwapIo(format!(
                    "permission denied creating '{}': current user cannot write to install directory (Waylode does not invoke sudo)",
                    install_target.display()
                ))
            } else {
                UpdaterError::SwapIo(format!(
                    "failed to create suite bin directory '{}': {e}",
                    install_target.display()
                ))
            }
        })?;
    }

    let incoming_dir =
        install_target.join(format!(".waylode-suite-incoming.{}", std::process::id()));
    let backup_dir = install_target.join(SUITE_BACKUP_DIR);
    refuse_if_symlink(&incoming_dir)?;
    refuse_if_symlink(&backup_dir)?;
    remove_path_if_exists(&incoming_dir)?;

    if let Err(e) = std::fs::create_dir_all(&incoming_dir) {
        return Err(if e.kind() == std::io::ErrorKind::PermissionDenied {
            UpdaterError::SwapIo(format!(
                "permission denied writing to '{}': current user cannot update this directory (Waylode does not invoke sudo)",
                install_target.display()
            ))
        } else {
            UpdaterError::SwapIo(format!(
                "failed to create temporary suite staging dir '{}': {e}",
                incoming_dir.display()
            ))
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&incoming_dir, std::fs::Permissions::from_mode(0o700));
    }

    let incoming_binaries: Vec<String> = if staged_is_dir {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&staged.staged_path).map_err(|e| {
            let _ = remove_path_if_exists(&incoming_dir);
            UpdaterError::SwapIo(format!(
                "failed to read staged suite dir '{}': {e}",
                staged.staged_path.display()
            ))
        })? {
            let entry = entry.map_err(|e| {
                let _ = remove_path_if_exists(&incoming_dir);
                UpdaterError::SwapIo(e.to_string())
            })?;
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path).map_err(|e| {
                let _ = remove_path_if_exists(&incoming_dir);
                UpdaterError::SwapIo(e.to_string())
            })?;
            if meta.file_type().is_symlink() {
                let _ = remove_path_if_exists(&incoming_dir);
                return Err(UpdaterError::SymlinkRefused(path.display().to_string()));
            }
            if !meta.file_type().is_file() {
                continue;
            }
            let raw_name = entry.file_name().to_string_lossy().into_owned();
            let bin_name = validate_suite_archive_entry_name(&raw_name).inspect_err(|_| {
                let _ = remove_path_if_exists(&incoming_dir);
            })?;
            let dst = incoming_dir.join(&bin_name);
            std::fs::copy(&path, &dst).map_err(|e| {
                let _ = remove_path_if_exists(&incoming_dir);
                UpdaterError::SwapIo(format!(
                    "failed to copy staged suite binary '{}' -> '{}': {e}",
                    path.display(),
                    dst.display()
                ))
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755)).map_err(
                    |e| {
                        let _ = remove_path_if_exists(&incoming_dir);
                        UpdaterError::SwapIo(format!(
                            "failed to chmod 0755 '{}': {e}",
                            dst.display()
                        ))
                    },
                )?;
            }
            names.push(bin_name);
        }
        names.sort();
        if names.is_empty() {
            let _ = remove_path_if_exists(&incoming_dir);
            return Err(UpdaterError::StagingIo(
                "staged suite directory contained no binaries".to_string(),
            ));
        }
        names
    } else {
        let archive_bytes = read_regular_file_bytes(&staged.staged_path).inspect_err(|_| {
            let _ = remove_path_if_exists(&incoming_dir);
        })?;
        extract_suite_tar_gz_safe(&archive_bytes, &incoming_dir).inspect_err(|_| {
            let _ = remove_path_if_exists(&incoming_dir);
        })?
    };

    for bin_name in &incoming_binaries {
        if let Err(err) = refuse_if_symlink(&install_target.join(bin_name)) {
            let _ = remove_path_if_exists(&incoming_dir);
            return Err(err);
        }
    }

    // What an earlier update backed up stays until the new version passed its
    // check: the version it would replace may never have passed one.
    if let Err(err) = keep_earlier_backup(install_target, &backup_dir) {
        let _ = remove_path_if_exists(&incoming_dir);
        return Err(err);
    }
    std::fs::create_dir_all(&backup_dir).map_err(|e| {
        let _ = remove_path_if_exists(&incoming_dir);
        UpdaterError::SwapIo(format!(
            "failed to create suite backup dir '{}': {e}",
            backup_dir.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&backup_dir, std::fs::Permissions::from_mode(0o700));
    }

    let mut swapped: Vec<SuiteSwappedBinary> = Vec::with_capacity(incoming_binaries.len());
    for bin_name in &incoming_binaries {
        let target_bin = install_target.join(bin_name);
        let backup_bin = backup_dir.join(bin_name);
        let incoming_bin = incoming_dir.join(bin_name);
        let had_previous = target_bin.exists();

        if had_previous {
            if let Err(err) = std::fs::rename(&target_bin, &backup_bin) {
                let _ = rollback_suite_binaries(install_target, &backup_dir, &swapped);
                let _ = remove_path_if_exists(&incoming_dir);
                return Err(UpdaterError::SwapIo(format!(
                    "failed to back up '{}' -> '{}': {err}",
                    target_bin.display(),
                    backup_bin.display()
                )));
            }
        }

        if let Err(err) = std::fs::rename(&incoming_bin, &target_bin) {
            if had_previous {
                let _ = std::fs::rename(&backup_bin, &target_bin);
            }
            let _ = rollback_suite_binaries(install_target, &backup_dir, &swapped);
            let _ = remove_path_if_exists(&incoming_dir);
            return Err(UpdaterError::SwapIo(format!(
                "atomic swap rename '{}' -> '{}' failed: {err}",
                incoming_bin.display(),
                target_bin.display()
            )));
        }

        swapped.push(SuiteSwappedBinary {
            name: bin_name.clone(),
            had_previous,
        });
    }
    let _ = remove_path_if_exists(&incoming_dir);

    let mut journal = SwapJournal {
        schema_version: 1,
        version: staged.version.clone(),
        previous_version: previous_version.to_string(),
        channel: staged.channel,
        install_kind: InstallKind::LinuxHeadlessSuite,
        install_target: install_target.to_path_buf(),
        backup_path: backup_dir.clone(),
        staged_path: staged.staged_path.clone(),
        state: "swapped".to_string(),
        gatekeeper_preserved: false,
        windows_metadata: None,
        suite_binaries: swapped.clone(),
        updated_at_unix: now_unix_secs(),
    };
    write_swap_journal(staging_dir, &journal)?;

    // The pins before the check, which may already start the new daemon.
    let checked = update_broker_pins(install_target, &backup_dir, &swapped)
        .map_err(|e| format!("the credential broker's pin manifest was not updated: {e}"))
        .and_then(|updated| launch_health_check(install_target).map(|()| updated));
    let broker_pins_updated = match checked {
        Ok(updated) => updated,
        Err(reason) => {
            let rollback_succeeded =
                rollback_suite_binaries(install_target, &backup_dir, &swapped).is_ok();
            journal.state = if rollback_succeeded {
                "rolled_back".to_string()
            } else {
                "rollback_failed".to_string()
            };
            journal.updated_at_unix = now_unix_secs();
            let _ = write_swap_journal(staging_dir, &journal);
            return Err(UpdaterError::SwapRolledBack {
                reason,
                rollback_succeeded,
            });
        }
    };

    journal.state = "verified".to_string();
    journal.updated_at_unix = now_unix_secs();
    write_swap_journal(staging_dir, &journal)?;
    remove_kept_backups(install_target);

    Ok(ApplySwapOutcome {
        applied: true,
        rolled_back: false,
        version: staged.version.clone(),
        previous_version: previous_version.to_string(),
        channel: staged.channel,
        install_kind: InstallKind::LinuxHeadlessSuite,
        install_target: install_target.to_string_lossy().into_owned(),
        backup_path: backup_dir.to_string_lossy().into_owned(),
        gatekeeper_preserved: false,
        windows_metadata: None,
        ptyd_preserves_terminals: true,
        broker_pins_updated,
    })
}

/// Applies a verified staged update to a headless Linux suite in place, and rolls
/// back to the previous version if `launch_health_check` fails.
///
/// Enforces:
/// 1. Refusal of every other install kind, before anything is read or written.
/// 2. Enterprise `policy.json` fail-closed (`updates_disabled`, `Rejected`).
/// 3. Busy-gated readiness (`active_build_leases`, `active_agent_runs`,
///    `active_git_mutations`), while allowing live `waylode-ptyd` terminals.
/// 4. Re-verification of staged payload SHA-256 + minisign signature (`O_NOFOLLOW`)
///    before touching `install_target`, the suite's bin directory.
/// 5. Post-swap `launch_health_check`; on error, automatically restores the backup.
///    An earlier backup is deleted only after this check passed.
///
/// A staged suite folder with an empty signature is one whose archive
/// `suite-lock.json` pins, and is compared with `staged.sha256` alone. A caller
/// that did not verify that lock itself must call [`authenticate_staged_suite`]
/// first.
#[allow(clippy::too_many_arguments)]
pub fn apply_staged_update_with_health_check<F>(
    staging_dir: &Path,
    staged: &StagedUpdate,
    install_kind: InstallKind,
    install_target: &Path,
    previous_version: &str,
    keyring: &UpdaterKeyring,
    workload: &BusyWorkloadSnapshot,
    outcome: &PolicyLoadOutcome,
    launch_health_check: F,
) -> Result<ApplySwapOutcome, UpdaterError>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    // 1. Refuse every kind that is not updated in place, before anything is read
    // or written.
    install_kind.require_self_swap()?;

    // 1b. Block unauthorized apply-time downgrades before touching disk.
    let current_ver = SemVer::parse(previous_version)?;
    let candidate_ver = SemVer::parse(&staged.version)?;
    if candidate_ver < current_ver && !staged.is_downgrade {
        return Err(UpdaterError::DowngradeRefused {
            current: previous_version.to_string(),
            candidate: staged.version.clone(),
        });
    }

    // 2. Enterprise policy + busy-gated readiness check.
    let validated = ValidatedUpdate {
        version: staged.version.clone(),
        channel: staged.channel,
        sha256: staged.sha256.clone(),
        url: String::new(),
        signature_verified: true,
    };
    let readiness = evaluate_update_readiness_with_policy(&validated, workload, outcome);
    if readiness.status == "disabled_by_policy" {
        return Err(UpdaterError::UpdatesDisabledByPolicy(
            readiness
                .defer_reasons
                .first()
                .cloned()
                .unwrap_or_else(|| "disabled by enterprise policy".to_string()),
        ));
    }
    if !readiness.ready_to_restart {
        return Err(UpdaterError::DeferredBusy(readiness.defer_reasons));
    }

    // 3. Refuse symlinks on staging and install targets.
    ensure_private_staging_dir(staging_dir)?;
    refuse_if_symlink(&staged.staged_path)?;
    refuse_if_symlink(install_target)?;

    // 4. Re-verify staged payload SHA-256 and minisign signature before touching install_target.
    let staged_is_dir = std::fs::symlink_metadata(&staged.staged_path)
        .map_err(|e| UpdaterError::StagingIo(format!("cannot stat staged payload: {e}")))?
        .file_type()
        .is_dir();

    if staged_is_dir {
        verify_staged_suite_directory(staging_dir, staged, keyring)?;
    } else {
        let payload_bytes = read_regular_file_bytes(&staged.staged_path)?;
        let actual_sha = sha256_hex(&payload_bytes);
        if actual_sha != staged.sha256.trim().to_ascii_lowercase() {
            return Err(UpdaterError::PayloadDigestMismatch {
                expected: staged.sha256.clone(),
                actual: actual_sha,
            });
        }
        verify_minisign_signature_with_keyring(
            keyring,
            &staged.signature,
            &payload_bytes,
            &staged.file_name,
            &staged.version,
        )?;
    }

    apply_linux_headless_suite_swap(
        staging_dir,
        staged,
        staged_is_dir,
        install_target,
        previous_version,
        launch_health_check,
    )
}

/// Rolls back the most recent swapped installation recorded in `swap-state.json`.
pub fn rollback_last_swap(staging_dir: &Path) -> Result<RollbackOutcome, UpdaterError> {
    let mut journal = load_swap_journal(staging_dir)?
        .ok_or_else(|| UpdaterError::SwapIo("no swap journal found to roll back".to_string()))?;
    if journal.install_kind == InstallKind::LinuxHeadlessSuite {
        rollback_suite_binaries(
            &journal.install_target,
            &journal.backup_path,
            &journal.suite_binaries,
        )?;
    } else {
        rollback_filesystem_swap(&journal.install_target, &journal.backup_path)?;
    }
    journal.state = "rolled_back".to_string();
    journal.updated_at_unix = now_unix_secs();
    write_swap_journal(staging_dir, &journal)?;
    Ok(RollbackOutcome {
        restored: true,
        restored_version: journal.previous_version,
        install_target: journal.install_target.to_string_lossy().into_owned(),
        backup_path: journal.backup_path.to_string_lossy().into_owned(),
    })
}

// ---------------------------------------------------------------------------
// SemVer, HTTPS validation, legacy manifest helpers, readiness gating
// ---------------------------------------------------------------------------

/// Parsed SemVer 2.0.0 core + optional prerelease identifiers for strict ordering.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SemVer {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<String>,
}

impl SemVer {
    fn parse(raw: &str) -> Result<Self, UpdaterError> {
        let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
        if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(UpdaterError::InvalidVersion(raw.to_string()));
        }
        let without_build = trimmed.split('+').next().unwrap_or(trimmed);
        let (core, pre_part) = match without_build.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (without_build, None),
        };
        let parts: Vec<&str> = core.split('.').collect();
        if parts.len() != 3 {
            return Err(UpdaterError::InvalidVersion(raw.to_string()));
        }
        let major = parts[0]
            .parse::<u64>()
            .map_err(|_| UpdaterError::InvalidVersion(raw.to_string()))?;
        let minor = parts[1]
            .parse::<u64>()
            .map_err(|_| UpdaterError::InvalidVersion(raw.to_string()))?;
        let patch = parts[2]
            .parse::<u64>()
            .map_err(|_| UpdaterError::InvalidVersion(raw.to_string()))?;
        let pre = match pre_part {
            Some(p) => {
                if p.is_empty() {
                    return Err(UpdaterError::InvalidVersion(raw.to_string()));
                }
                let segs: Vec<String> = p.split('.').map(str::to_string).collect();
                if segs.iter().any(|s| {
                    s.is_empty() || !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                }) {
                    return Err(UpdaterError::InvalidVersion(raw.to_string()));
                }
                segs
            }
            None => Vec::new(),
        };
        Ok(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => {
                    for (a, b) in self.pre.iter().zip(other.pre.iter()) {
                        let ord = match (a.parse::<u64>(), b.parse::<u64>()) {
                            (Ok(na), Ok(nb)) => na.cmp(&nb),
                            (Ok(_), Err(_)) => Ordering::Less,
                            (Err(_), Ok(_)) => Ordering::Greater,
                            (Err(_), Err(_)) => a.cmp(b),
                        };
                        if ord != Ordering::Equal {
                            return ord;
                        }
                    }
                    self.pre.len().cmp(&other.pre.len())
                }
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Validates that `raw` is a strict HTTPS URL without userinfo or control chars.
pub fn validate_https_url(raw: &str) -> Result<String, UpdaterError> {
    if raw.is_empty() || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(UpdaterError::InsecureUrl(
            "URL is empty or contains whitespace/control characters".to_string(),
        ));
    }
    let parsed =
        Url::parse(raw).map_err(|e| UpdaterError::InsecureUrl(format!("malformed URL: {e}")))?;
    if parsed.scheme() != "https" {
        return Err(UpdaterError::InsecureUrl(format!(
            "expected https:// scheme, got '{}'",
            parsed.scheme()
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(UpdaterError::InsecureUrl(
            "userinfo is not permitted in update URLs".to_string(),
        ));
    }
    let Some(host) = parsed.host_str() else {
        return Err(UpdaterError::InsecureUrl("missing host".to_string()));
    };
    if host.is_empty() {
        return Err(UpdaterError::InsecureUrl("empty host".to_string()));
    }
    Ok(parsed.to_string())
}

/// Validates an updater manifest or download URL against the strict host and
/// path allowlist:
/// - Enterprise `custom_base_url` pins URLs to the policy-specified HTTPS base.
/// - Public OSS channels (`oss-stable`, `oss-beta`) permit downloads from
///   `https://github.com/bharathvbcr/WayLode/releases/download/...`
///   and dedicated release mirror downloads from
///   `https://github.com/bharathvbcr/waylode-releases/releases/download/...`.
/// - Labs channels (`labs-stable`, `labs-beta`) permit the configured HTTPS
///   entitlement broker origin (`/v1/updates/channels/labs-...` and
///   `/v1/updates/download/...`) as well as public `bharathvbcr/WayLode`
///   and `bharathvbcr/waylode-releases` release downloads, while refusing
///   arbitrary third-party hosts.
pub fn validate_updater_url(
    raw: &str,
    channel: ReleaseChannel,
    custom_base_url: Option<&str>,
    broker_origin: Option<&str>,
) -> Result<String, UpdaterError> {
    let url = validate_https_url(raw)?;
    if custom_base_url.is_some() {
        enforce_custom_base_url(&url, custom_base_url)?;
        return Ok(url);
    }

    let public_releases_prefix = format!(
        "{}/releases/download/",
        REPOSITORY_URL
            .trim_end_matches(".git")
            .trim_end_matches('/')
    );
    const DEDICATED_PUBLIC_RELEASES_PREFIX: &str =
        "https://github.com/bharathvbcr/waylode-releases/releases/download/";
    if url.starts_with(&public_releases_prefix) || url.starts_with(DEDICATED_PUBLIC_RELEASES_PREFIX)
    {
        return Ok(url);
    }

    if channel.requires_labs_entitlement() {
        if let Some(origin) = broker_origin {
            let valid_origin = validate_https_url(origin)?;
            let normalized = valid_origin.trim_end_matches('/');
            let manifests_prefix = format!("{normalized}/v1/updates/channels/labs-");
            let downloads_prefix = format!("{normalized}/v1/updates/download/");
            if url.starts_with(&manifests_prefix) || url.starts_with(&downloads_prefix) {
                return Ok(url);
            }
        }
    }

    Err(UpdaterError::InsecureUrl(format!(
        "URL is not on an allowlisted updater origin for channel '{}': {url}",
        channel.as_str()
    )))
}

const SUITE_STAGED_MANIFEST_FILE: &str = "suite-staged-manifest.json";
const SUITE_STAGED_ARCHIVE_FILE: &str = "suite-staged-archive.tar.gz";
const SUITE_STAGED_LOCK_FILE: &str = "suite-staged-lock.json";
const SUITE_STAGED_LOCK_BUNDLE_FILE: &str = "suite-staged-lock.json.sigstore.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct StagedSuiteDigestManifest {
    schema: u32,
    archive_name: String,
    archive_sha256: String,
    binaries: BTreeMap<String, String>,
}

fn hash_suite_tar_gz_entries(
    archive_bytes: &[u8],
) -> Result<BTreeMap<String, String>, UpdaterError> {
    let mut decoder = flate2::read::GzDecoder::new(archive_bytes);
    let mut tar_bytes = Vec::new();
    decoder
        .by_ref()
        .take(MAX_PAYLOAD_BYTES.saturating_add(1))
        .read_to_end(&mut tar_bytes)
        .map_err(|e| UpdaterError::StagingIo(format!("failed to decompress suite .tar.gz: {e}")))?;
    if tar_bytes.len() as u64 > MAX_PAYLOAD_BYTES {
        return Err(UpdaterError::PayloadTooLarge {
            size: tar_bytes.len() as u64,
            max: MAX_PAYLOAD_BYTES,
        });
    }

    let mut offset = 0usize;
    let mut pending_pax_path: Option<String> = None;
    let mut pending_gnu_longname: Option<String> = None;
    let mut digests = BTreeMap::new();

    while offset + 512 <= tar_bytes.len() {
        let header = &tar_bytes[offset..offset + 512];
        offset += 512;
        if header.iter().all(|&b| b == 0) {
            break;
        }

        let size = parse_tar_octal(&header[124..136])? as usize;
        let typeflag = header[156];
        let padded_size = size.div_ceil(512).saturating_mul(512);
        if offset.saturating_add(padded_size) > tar_bytes.len() {
            return Err(UpdaterError::StagingIo(
                "truncated tar entry in suite archive".to_string(),
            ));
        }
        let data = &tar_bytes[offset..offset + size];
        offset += padded_size;

        match typeflag {
            b'x' => {
                pending_pax_path = parse_pax_path(data);
            }
            b'g' => {}
            b'L' => {
                pending_gnu_longname = Some(parse_tar_cstr(data)?);
            }
            b'1' | b'2' => {
                let raw_name = pending_pax_path
                    .take()
                    .or_else(|| pending_gnu_longname.take())
                    .unwrap_or_else(|| parse_tar_cstr(&header[0..100]).unwrap_or_default());
                return Err(UpdaterError::SymlinkRefused(format!(
                    "suite archive contains link entry '{raw_name}'"
                )));
            }
            b'5' => {
                let raw_name = pending_pax_path
                    .take()
                    .or_else(|| pending_gnu_longname.take())
                    .unwrap_or_else(|| {
                        let name = parse_tar_cstr(&header[0..100]).unwrap_or_default();
                        let prefix = parse_tar_cstr(&header[345..500]).unwrap_or_default();
                        if prefix.is_empty() {
                            name
                        } else {
                            format!("{prefix}/{name}")
                        }
                    });
                if raw_name.starts_with('/') || raw_name.split('/').any(|p| p == "..") {
                    return Err(UpdaterError::StagingIo(format!(
                        "refusing unsafe directory entry '{raw_name}' in suite archive"
                    )));
                }
            }
            b'0' | 0 => {
                let raw_name = pending_pax_path
                    .take()
                    .or_else(|| pending_gnu_longname.take())
                    .unwrap_or_else(|| {
                        let name = parse_tar_cstr(&header[0..100]).unwrap_or_default();
                        let prefix = parse_tar_cstr(&header[345..500]).unwrap_or_default();
                        if prefix.is_empty() {
                            name
                        } else {
                            format!("{prefix}/{name}")
                        }
                    });
                let bin_name = validate_suite_archive_entry_name(&raw_name)?;
                if digests.insert(bin_name.clone(), sha256_hex(data)).is_some() {
                    return Err(UpdaterError::StagingIo(format!(
                        "duplicate binary '{bin_name}' in suite archive"
                    )));
                }
            }
            other => {
                return Err(UpdaterError::StagingIo(format!(
                    "refusing unsupported tar entry type '{}' in suite archive",
                    other as char
                )));
            }
        }
    }

    if digests.is_empty() {
        return Err(UpdaterError::StagingIo(
            "suite archive contained no binaries".to_string(),
        ));
    }
    Ok(digests)
}

fn persist_staged_suite_verification(
    staging_dir: &Path,
    archive_name: &str,
    archive_sha256: &str,
    archive_bytes: &[u8],
    binaries: BTreeMap<String, String>,
) -> Result<(), UpdaterError> {
    let archive_path = staging_dir.join(SUITE_STAGED_ARCHIVE_FILE);
    write_private_atomic(&archive_path, archive_bytes)?;
    let manifest = StagedSuiteDigestManifest {
        schema: 1,
        archive_name: archive_name.to_string(),
        archive_sha256: archive_sha256.to_string(),
        binaries,
    };
    let manifest_json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| UpdaterError::StagingIo(format!("failed to serialize suite manifest: {e}")))?;
    let manifest_path = staging_dir.join(SUITE_STAGED_MANIFEST_FILE);
    write_private_atomic(&manifest_path, format!("{manifest_json}\n").as_bytes())?;
    Ok(())
}

/// Puts the signed documents that pin a staged archive beside it, for the process
/// that applies the update: see [`authenticate_staged_suite`].
pub fn persist_staged_suite_lock(
    staging_dir: &Path,
    lock: &VerifiedSuiteLock,
) -> Result<(), UpdaterError> {
    write_private_atomic(
        &staging_dir.join(SUITE_STAGED_LOCK_FILE),
        &lock.lockfile_bytes,
    )?;
    write_private_atomic(
        &staging_dir.join(SUITE_STAGED_LOCK_BUNDLE_FILE),
        &lock.bundle_bytes,
    )
}

/// Proves where a staged update that carries no minisign signature came from, for
/// a process that got `staged` from another one: the lock and bundle
/// [`persist_staged_suite_lock`] left in `staging_dir` must verify for the version
/// `staged` names and pin its archive digest. Refuses an unsigned update without
/// them. A signed one is left to [`apply_staged_update_with_health_check`], which
/// checks it against the keyring.
pub fn authenticate_staged_suite(
    staging_dir: &Path,
    staged: &StagedUpdate,
    custom_base_url: Option<&str>,
) -> Result<(), UpdaterError> {
    authenticate_staged_suite_with_verifier(
        staging_dir,
        staged,
        custom_base_url,
        |lock, bundle, identity, issuer| {
            verify_suite_lockfile_with_cosign_binary("cosign", lock, bundle, identity, issuer)
        },
    )
}

fn authenticate_staged_suite_with_verifier<F>(
    staging_dir: &Path,
    staged: &StagedUpdate,
    custom_base_url: Option<&str>,
    verifier: F,
) -> Result<(), UpdaterError>
where
    F: FnOnce(&[u8], &[u8], &str, &str) -> Result<(), UpdaterError>,
{
    if !staged.signature.trim().is_empty() {
        return Ok(());
    }
    let read = |name: &str| {
        read_regular_file_bytes(&staging_dir.join(name)).map_err(|e| {
            UpdaterError::InvalidSignature(format!(
                "the staged update is unsigned and its signed suite-lock.json is missing or unreadable: {e}"
            ))
        })
    };
    let asset = resolve_verified_suite_lockfile_asset(
        &read(SUITE_STAGED_LOCK_FILE)?,
        &read(SUITE_STAGED_LOCK_BUNDLE_FILE)?,
        &staged.version,
        std::env::consts::ARCH,
        staged.channel,
        custom_base_url,
        None,
        verifier,
    )?;
    let actual = staged.sha256.trim().to_ascii_lowercase();
    if actual != asset.sha256 {
        return Err(UpdaterError::PayloadDigestMismatch {
            expected: asset.sha256,
            actual,
        });
    }
    Ok(())
}

fn verify_staged_suite_directory(
    staging_dir: &Path,
    staged: &StagedUpdate,
    keyring: &UpdaterKeyring,
) -> Result<(), UpdaterError> {
    let expected_archive_sha = staged.sha256.trim().to_ascii_lowercase();
    if expected_archive_sha.len() != 64
        || !expected_archive_sha.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err(UpdaterError::InvalidSha256(staged.sha256.clone()));
    }

    let manifest_path = staging_dir.join(SUITE_STAGED_MANIFEST_FILE);
    let manifest_bytes = read_regular_file_bytes(&manifest_path).map_err(|e| {
        UpdaterError::StagingIo(format!(
            "missing or unreadable staged suite digest manifest '{}': {e}",
            manifest_path.display()
        ))
    })?;
    let manifest: StagedSuiteDigestManifest =
        serde_json::from_slice(&manifest_bytes).map_err(|e| {
            UpdaterError::StagingIo(format!("invalid staged suite digest manifest: {e}"))
        })?;
    if manifest.schema != 1 || manifest.binaries.is_empty() {
        return Err(UpdaterError::StagingIo(
            "invalid or empty staged suite digest manifest".to_string(),
        ));
    }
    if manifest.archive_sha256.trim().to_ascii_lowercase() != expected_archive_sha {
        return Err(UpdaterError::PayloadDigestMismatch {
            expected: expected_archive_sha,
            actual: manifest.archive_sha256,
        });
    }

    let archive_path = staging_dir.join(SUITE_STAGED_ARCHIVE_FILE);
    let archive_bytes = read_regular_file_bytes(&archive_path).map_err(|e| {
        UpdaterError::StagingIo(format!(
            "missing or unreadable staged suite archive '{}': {e}",
            archive_path.display()
        ))
    })?;
    let actual_archive_sha = sha256_hex(&archive_bytes);
    if actual_archive_sha != expected_archive_sha {
        return Err(UpdaterError::PayloadDigestMismatch {
            expected: expected_archive_sha,
            actual: actual_archive_sha,
        });
    }
    if !staged.signature.trim().is_empty() {
        verify_minisign_signature_with_keyring(
            keyring,
            &staged.signature,
            &archive_bytes,
            &staged.file_name,
            &staged.version,
        )?;
    }

    let archive_digests = hash_suite_tar_gz_entries(&archive_bytes)?;
    if archive_digests != manifest.binaries {
        return Err(UpdaterError::StagingIo(
            "staged suite digest manifest disagrees with verified archive contents".to_string(),
        ));
    }

    let mut staged_digests = BTreeMap::new();
    for entry in std::fs::read_dir(&staged.staged_path).map_err(|e| {
        UpdaterError::StagingIo(format!(
            "failed to read staged suite dir '{}': {e}",
            staged.staged_path.display()
        ))
    })? {
        let entry = entry.map_err(|e| UpdaterError::StagingIo(e.to_string()))?;
        let path = entry.path();
        let meta =
            std::fs::symlink_metadata(&path).map_err(|e| UpdaterError::StagingIo(e.to_string()))?;
        if meta.file_type().is_symlink() {
            return Err(UpdaterError::SymlinkRefused(path.display().to_string()));
        }
        if !meta.file_type().is_file() {
            return Err(UpdaterError::StagingIo(format!(
                "unexpected non-file entry '{}' in staged suite directory",
                path.display()
            )));
        }
        let raw_name = entry.file_name().to_string_lossy().into_owned();
        let bin_name = validate_suite_archive_entry_name(&raw_name)?;
        let bytes = read_regular_file_bytes(&path)?;
        let actual_sha = sha256_hex(&bytes);
        let Some(expected_sha) = manifest.binaries.get(&bin_name) else {
            return Err(UpdaterError::StagingIo(format!(
                "unexpected staged suite binary '{bin_name}' not in verified manifest"
            )));
        };
        if actual_sha != *expected_sha {
            return Err(UpdaterError::PayloadDigestMismatch {
                expected: expected_sha.clone(),
                actual: actual_sha,
            });
        }
        staged_digests.insert(bin_name, actual_sha);
    }

    if staged_digests.len() != manifest.binaries.len() {
        return Err(UpdaterError::StagingIo(
            "staged suite directory is missing one or more verified binaries".to_string(),
        ));
    }
    Ok(())
}

fn has_valid_release_tag_suffix(url: &str, prefix: &str) -> bool {
    let Some(rest) = url.strip_prefix(prefix) else {
        return false;
    };
    !rest.is_empty()
        && !rest.contains('/')
        && !rest.contains('?')
        && !rest.contains('#')
        && rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Validates a release-notes URL against the strict allowlist aligned with
/// [`validate_updater_url`]:
/// - Enterprise `custom_base_url` pins `notes_url` strictly via
///   [`enforce_custom_base_url`] without falling back to public GitHub.
/// - Public channels permit only HTTPS `/releases/tag/<tag>` URLs on
///   `REPOSITORY_URL` and `https://github.com/bharathvbcr/waylode-releases`.
/// - Labs channels additionally permit `/releases/tag/<tag>` on the configured
///   HTTPS Labs broker origin.
pub fn validate_release_notes_url(
    raw: &str,
    channel: ReleaseChannel,
    custom_base_url: Option<&str>,
    broker_origin: Option<&str>,
) -> Result<String, UpdaterError> {
    let url = validate_https_url(raw)?;
    if custom_base_url.is_some() {
        enforce_custom_base_url(&url, custom_base_url)?;
        return Ok(url);
    }

    let public_notes_prefix = format!(
        "{}/releases/tag/",
        REPOSITORY_URL
            .trim_end_matches(".git")
            .trim_end_matches('/')
    );
    const DEDICATED_PUBLIC_NOTES_PREFIX: &str =
        "https://github.com/bharathvbcr/waylode-releases/releases/tag/";
    if has_valid_release_tag_suffix(&url, &public_notes_prefix)
        || has_valid_release_tag_suffix(&url, DEDICATED_PUBLIC_NOTES_PREFIX)
    {
        return Ok(url);
    }

    if channel.requires_labs_entitlement() {
        if let Some(origin) = broker_origin {
            let valid_origin = validate_https_url(origin)?;
            let normalized = valid_origin.trim_end_matches('/');
            let broker_notes_prefix = format!("{normalized}/releases/tag/");
            if has_valid_release_tag_suffix(&url, &broker_notes_prefix) {
                return Ok(url);
            }
        }
    }

    Err(UpdaterError::InsecureUrl(format!(
        "release notes URL is not on an allowlisted origin for channel '{}': {url}",
        channel.as_str()
    )))
}

fn deterministic_release_notes_url(
    version: &str,
    custom_base_url: Option<&str>,
) -> Result<String, UpdaterError> {
    let clean = version.trim();
    let tag = if clean.contains("-labs.") {
        format!("labs-{clean}")
    } else if let Some((_, date)) = clean.split_once("-nightly.") {
        format!("nightly-{date}")
    } else {
        format!("v{clean}")
    };
    let base = if let Some(custom) = custom_base_url {
        validate_https_url(custom)?
            .trim_end_matches('/')
            .to_string()
    } else {
        REPOSITORY_URL
            .trim_end_matches(".git")
            .trim_end_matches('/')
            .to_string()
    };
    validate_https_url(&format!("{base}/releases/tag/{tag}"))
}

fn resolve_and_verify_notes_url(
    manifest_notes_url: &str,
    meta: &SignedUpdateMeta,
    channel: ReleaseChannel,
    custom_base_url: Option<&str>,
    broker_origin: Option<&str>,
) -> Result<String, UpdaterError> {
    let validated_manifest =
        validate_release_notes_url(manifest_notes_url, channel, custom_base_url, broker_origin)?;
    match meta.notes_url.as_deref() {
        Some(signed_raw) => {
            let validated_signed =
                validate_release_notes_url(signed_raw, channel, custom_base_url, broker_origin)?;
            if validated_manifest != validated_signed {
                return Err(UpdaterError::InvalidSignature(format!(
                    "manifest notes_url '{validated_manifest}' does not match signed meta.notes_url '{validated_signed}'"
                )));
            }
            Ok(validated_signed)
        }
        None => {
            let derived = deterministic_release_notes_url(meta.version.trim(), custom_base_url)?;
            validate_release_notes_url(&derived, channel, custom_base_url, broker_origin)
        }
    }
}

/// Canonical byte payload signed by the Waylode release signing key (legacy format).
pub fn canonical_manifest_payload(manifest: &UpdateManifest) -> Vec<u8> {
    let target = manifest.target.as_deref().unwrap_or("");
    format!(
        "waylode-update-v1\nversion={}\nchannel={}\ntarget={}\nurl={}\nsha256={}\n",
        manifest.version.trim(),
        manifest.channel.as_str(),
        target.trim(),
        manifest.url.trim(),
        manifest.sha256.trim().to_ascii_lowercase(),
    )
    .into_bytes()
}

/// Verifies the Ed25519 signature carried in `manifest.signature` against
/// `verifying_key_bytes`.
pub fn verify_manifest_signature(
    manifest: &UpdateManifest,
    verifying_key_bytes: &[u8; 32],
) -> Result<(), UpdaterError> {
    let key = VerifyingKey::from_bytes(verifying_key_bytes)
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid verifying key: {e}")))?;
    let sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(manifest.signature.trim())
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid base64 signature: {e}")))?;
    let sig_array: [u8; 64] = sig_bytes.try_into().map_err(|_| {
        UpdaterError::InvalidSignature("Ed25519 signature must decode to 64 bytes".to_string())
    })?;
    let signature = Signature::from_bytes(&sig_array);
    let payload = canonical_manifest_payload(manifest);
    key.verify(&payload, &signature)
        .map_err(|_| UpdaterError::InvalidSignature("Ed25519 signature mismatch".to_string()))
}

/// Parses and validates a legacy single-platform signed update manifest JSON document.
pub fn validate_manifest_json(
    json: &str,
    current_version: &str,
    subscribed_channel: ReleaseChannel,
    verifying_key_bytes: &[u8; 32],
) -> Result<ValidatedUpdate, UpdaterError> {
    let manifest: UpdateManifest =
        serde_json::from_str(json).map_err(|e| UpdaterError::InvalidManifestJson(e.to_string()))?;
    validate_manifest(
        &manifest,
        current_version,
        subscribed_channel,
        verifying_key_bytes,
    )
}

/// Validates a parsed [`UpdateManifest`] against active enterprise `policy.json`.
pub fn validate_manifest(
    manifest: &UpdateManifest,
    current_version: &str,
    subscribed_channel: ReleaseChannel,
    verifying_key_bytes: &[u8; 32],
) -> Result<ValidatedUpdate, UpdaterError> {
    validate_manifest_with_policy(
        manifest,
        current_version,
        subscribed_channel,
        verifying_key_bytes,
        &load_enterprise_policy(),
    )
}

/// Validates a parsed [`UpdateManifest`] under an explicit [`PolicyLoadOutcome`].
pub fn validate_manifest_with_policy(
    manifest: &UpdateManifest,
    current_version: &str,
    subscribed_channel: ReleaseChannel,
    verifying_key_bytes: &[u8; 32],
    outcome: &PolicyLoadOutcome,
) -> Result<ValidatedUpdate, UpdaterError> {
    let mut effective_channel = subscribed_channel;
    let mut required_base_url: Option<&str> = None;

    match outcome {
        PolicyLoadOutcome::Rejected { reason, .. } => {
            return Err(UpdaterError::UpdatesDisabledByPolicy(reason.clone()));
        }
        PolicyLoadOutcome::Loaded { policy, path } => {
            if policy.updates_disabled == Some(true) {
                return Err(UpdaterError::UpdatesDisabledByPolicy(format!(
                    "updates_disabled is true in '{}'",
                    path.display()
                )));
            }
            if let Some(ref pinned_raw) = policy.pinned_channel {
                effective_channel = ReleaseChannel::parse(pinned_raw)?;
            }
            if let Some(ref base) = policy.custom_update_base_url {
                required_base_url = Some(base.as_str());
            }
        }
        PolicyLoadOutcome::Absent => {}
    }

    let current = SemVer::parse(current_version)?;
    let candidate = SemVer::parse(&manifest.version)?;
    if candidate < current {
        return Err(UpdaterError::DowngradeRefused {
            current: current_version.to_string(),
            candidate: manifest.version.clone(),
        });
    }
    if !effective_channel.accepts(manifest.channel) {
        return Err(UpdaterError::ChannelMismatch {
            subscribed: effective_channel,
            manifest: manifest.channel,
        });
    }
    let sha256 = manifest.sha256.trim().to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(UpdaterError::InvalidSha256(manifest.sha256.clone()));
    }
    let url = validate_https_url(&manifest.url)?;
    enforce_custom_base_url(&url, required_base_url)?;
    if let Some(notes_url) = manifest.notes_url.as_deref() {
        validate_https_url(notes_url)?;
    }
    verify_manifest_signature(manifest, verifying_key_bytes)?;
    Ok(ValidatedUpdate {
        version: manifest.version.trim().to_string(),
        channel: manifest.channel,
        sha256,
        url,
        signature_verified: true,
    })
}

/// Computes the live [`BusyWorkloadSnapshot`] from on-disk build leases,
/// cross-process agent work (`workbench.sqlite` and `host-load.v1` snapshots),
/// and in-process Git mutation guards using explicit `config_dir` / `state_dir`
/// paths. Shared across desktop (`commands::updater`), `wayloded`, and offline
/// `wl update apply` fallback so all three enforce identical busy gating.
pub fn collect_host_busy_workload_snapshot_in(
    config_dir: Option<&Path>,
    state_dir: Option<&Path>,
    ptyd_preserved_terminals: usize,
) -> BusyWorkloadSnapshot {
    let dirs: Vec<&Path> = config_dir
        .into_iter()
        .chain(state_dir.filter(|state| config_dir != Some(*state)))
        .collect();

    #[cfg(unix)]
    let active_build_leases = dirs
        .iter()
        .filter_map(|dir| {
            crate::sysload::lease::Dir::open(&crate::sysload::lease::lease_dir(dir)).ok()
        })
        .map(|leases| {
            leases
                .board(&crate::sysload::lease::Own::default())
                .occupied()
        })
        .sum();
    #[cfg(not(unix))]
    let active_build_leases = 0;

    let active_agent_runs = usize::from(
        dirs.iter()
            .any(|dir| crate::sysload::sampler::active_agent_work_present(dir)),
    );

    let active_git_mutations = crate::engine::git_writer::active_git_mutation_count();

    BusyWorkloadSnapshot {
        active_build_leases,
        active_agent_runs,
        active_git_mutations,
        ptyd_preserved_terminals,
    }
}

/// Computes the live [`BusyWorkloadSnapshot`] for the current host profile.
pub fn collect_host_busy_workload_snapshot(
    ptyd_preserved_terminals: usize,
) -> BusyWorkloadSnapshot {
    let config_dir = crate::path_layout::config_dir();
    let state_dir = crate::path_layout::state_dir();
    collect_host_busy_workload_snapshot_in(
        config_dir.as_deref(),
        state_dir.as_deref(),
        ptyd_preserved_terminals,
    )
}

/// Evaluates whether the app may prompt to restart and apply `update`,
/// checking enterprise `policy.json` first and deferring while active builds,
/// agent runs, or git mutations hold leases.
///
/// Live terminals managed by `waylode-ptyd` survive an app restart and do NOT
/// block update readiness.
pub fn evaluate_update_readiness(
    update: &ValidatedUpdate,
    workload: &BusyWorkloadSnapshot,
) -> UpdateReadiness {
    evaluate_update_readiness_with_policy(update, workload, &load_enterprise_policy())
}

/// Evaluates update readiness under an explicit [`PolicyLoadOutcome`].
pub fn evaluate_update_readiness_with_policy(
    update: &ValidatedUpdate,
    workload: &BusyWorkloadSnapshot,
    outcome: &PolicyLoadOutcome,
) -> UpdateReadiness {
    let ptyd_note = if workload.ptyd_preserved_terminals > 0 {
        format!(
            "waylode-ptyd will preserve {} live terminal session(s) across restart.",
            workload.ptyd_preserved_terminals
        )
    } else {
        "waylode-ptyd preserves terminal sessions across restart.".to_string()
    };

    let policy_block_reason = match outcome {
        PolicyLoadOutcome::Rejected { reason, .. } => Some(format!(
            "enterprise policy failed validation (failing closed): {reason}"
        )),
        PolicyLoadOutcome::Loaded { policy, path } if policy.updates_disabled == Some(true) => {
            Some(format!(
                "updates disabled by enterprise policy '{}'",
                path.display()
            ))
        }
        _ => None,
    };
    if let Some(reason) = policy_block_reason {
        return UpdateReadiness {
            version: update.version.clone(),
            channel: update.channel,
            ready_to_restart: false,
            status: "disabled_by_policy".to_string(),
            defer_reasons: vec![reason],
            terminals_preserved_by_ptyd: true,
            ptyd_note,
        };
    }

    let mut defer_reasons = Vec::new();
    if workload.active_build_leases > 0 {
        defer_reasons.push(format!(
            "{} active build lease(s)",
            workload.active_build_leases
        ));
    }
    if workload.active_agent_runs > 0 {
        defer_reasons.push(format!(
            "{} active agent run(s)",
            workload.active_agent_runs
        ));
    }
    if workload.active_git_mutations > 0 {
        defer_reasons.push(format!(
            "{} git mutation(s) in progress",
            workload.active_git_mutations
        ));
    }

    let ready_to_restart = defer_reasons.is_empty();

    UpdateReadiness {
        version: update.version.clone(),
        channel: update.channel,
        ready_to_restart,
        status: if ready_to_restart {
            "ready".to_string()
        } else {
            "deferred_busy".to_string()
        },
        defer_reasons,
        terminals_preserved_by_ptyd: true,
        ptyd_note,
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Zero-dependency RFC 7693 BLAKE2b-512 used for minisign `"ED"` prehashed signatures.
fn blake2b_512(input: &[u8]) -> [u8; 64] {
    const IV: [u64; 8] = [
        0x6a09e667f3bcc908,
        0xbb67ae8584caa73b,
        0x3c6ef372fe94f82b,
        0xa54ff53a5f1d36f1,
        0x510e527fade682d1,
        0x9b05688c2b3e6c1f,
        0x1f83d9abfb41bd6b,
        0x5be0cd19137e2179,
    ];
    const SIGMA: [[usize; 16]; 12] = [
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
        [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
        [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
        [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
        [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
        [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
        [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
        [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
        [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    ];

    fn g(v: &mut [u64; 16], a: usize, b: usize, c: usize, d: usize, x: u64, y: u64) {
        v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
        v[d] = (v[d] ^ v[a]).rotate_right(32);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_right(24);
        v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
        v[d] = (v[d] ^ v[a]).rotate_right(16);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_right(63);
    }

    fn compress(h: &mut [u64; 8], block: &[u8; 128], t: u128, last: bool) {
        let mut m = [0u64; 16];
        for (i, word) in m.iter_mut().enumerate() {
            let o = i * 8;
            *word = u64::from_le_bytes([
                block[o],
                block[o + 1],
                block[o + 2],
                block[o + 3],
                block[o + 4],
                block[o + 5],
                block[o + 6],
                block[o + 7],
            ]);
        }
        let mut v = [0u64; 16];
        v[..8].copy_from_slice(h);
        v[8..].copy_from_slice(&IV);
        v[12] ^= t as u64;
        v[13] ^= (t >> 64) as u64;
        if last {
            v[14] = !v[14];
        }
        for s in &SIGMA {
            g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
            g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
            g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
            g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
            g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
            g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
            g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
            g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
        }
        for i in 0..8 {
            h[i] ^= v[i] ^ v[i + 8];
        }
    }

    let mut h = IV;
    h[0] ^= 0x0101_0000 ^ 64;
    let mut offset = 0usize;
    let mut t: u128 = 0;

    while input.len().saturating_sub(offset) > 128 {
        let mut block = [0u8; 128];
        block.copy_from_slice(&input[offset..offset + 128]);
        t += 128;
        compress(&mut h, &block, t, false);
        offset += 128;
    }

    let rem = input.len() - offset;
    let mut last_block = [0u8; 128];
    last_block[..rem].copy_from_slice(&input[offset..]);
    t += rem as u128;
    compress(&mut h, &last_block, t, true);

    let mut out = [0u8; 64];
    for (i, word) in h.iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(&word.to_le_bytes());
    }
    out
}

/// Cryptographically and policy-verified target handed off from the Rust
/// pre-flight gate to the custom Rust downloader/stager (or the read-only
/// fallback notifier).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifiedUpdaterTarget {
    pub version: String,
    pub channel: ReleaseChannel,
    pub platform: String,
    pub url: String,
    pub signature: String,
    pub sha256: String,
    pub file_name: String,
    pub notes_url: String,
    pub critical: bool,
}

/// Outcome of the authoritative Rust pre-flight gate on a [`ChannelManifest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreflightDecision {
    UpToDate {
        current: String,
        latest: String,
    },
    Halted {
        version: String,
        reason: String,
    },
    DeferredRollout {
        version: String,
        bucket: u8,
        rollout_percent: u8,
    },
    Eligible(VerifiedUpdaterTarget),
}

/// Error returned by the dual-layer verification gate combining Rust pre-flight
/// and payload/staging signature verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DualLayerError {
    Preflight(UpdaterError),
    NotEligible(Box<PreflightDecision>),
    PluginVerificationFailed(String),
}

impl fmt::Display for DualLayerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Preflight(err) => write!(f, "pre-flight manifest check failed: {err}"),
            Self::NotEligible(decision) => write!(f, "update not eligible: {decision:?}"),
            Self::PluginVerificationFailed(msg) => {
                write!(f, "custom updater payload verification failed: {msg}")
            }
        }
    }
}

impl std::error::Error for DualLayerError {}

/// Verifies a base64-encoded minisign signature box (`Ed` or `ED` BLAKE2b-512)
/// over `content`, checking key ID, Ed25519 signature over `content`, global
/// signature over `sig || trusted_comment`, and `file:<expected_file>` /
/// `version:<expected_version>` bindings inside the trusted comment.
pub fn verify_minisign_signature(
    encoded_pubkey: &str,
    encoded_sig_box: &str,
    content: &[u8],
    expected_file: &str,
    expected_version: &str,
) -> Result<(), UpdaterError> {
    let (key_id, verifying_key) = parse_minisign_pubkey(encoded_pubkey)?;
    verify_minisign_signature_box(
        encoded_sig_box,
        Some(content),
        expected_file,
        expected_version,
        &key_id,
        &verifying_key,
    )
}

fn enforce_custom_base_url(url: &str, required_base_url: Option<&str>) -> Result<(), UpdaterError> {
    if let Some(expected_base) = required_base_url {
        let normalized_base = expected_base.trim_end_matches('/');
        let matches = url == normalized_base
            || url
                .strip_prefix(normalized_base)
                .is_some_and(|rest| rest.starts_with('/'));
        if !matches {
            return Err(UpdaterError::CustomUpdateUrlMismatch {
                expected_base: expected_base.to_string(),
                actual: url.to_string(),
            });
        }
    }
    Ok(())
}

/// Authoritative Rust pre-flight manifest verifier with explicit current
/// channel, Labs entitlement gating, and track-aware downgrade policy.
#[allow(clippy::too_many_arguments)]
pub fn preflight_verify_channel_manifest_with_options(
    manifest: &ChannelManifest,
    current_version: &str,
    current_channel: ReleaseChannel,
    subscribed_channel: ReleaseChannel,
    platform_key: &str,
    install_id: &str,
    manual: bool,
    keyring: &UpdaterKeyring,
    outcome: &PolicyLoadOutcome,
    entitlement: &LabsEntitlementState,
    downgrade_policy: DowngradePolicy,
) -> Result<PreflightDecision, UpdaterError> {
    let mut effective_channel = subscribed_channel;
    let mut required_base_url: Option<&str> = None;

    match outcome {
        PolicyLoadOutcome::Rejected { reason, .. } => {
            return Err(UpdaterError::UpdatesDisabledByPolicy(reason.clone()));
        }
        PolicyLoadOutcome::Loaded { policy, path } => {
            if policy.updates_disabled == Some(true) {
                return Err(UpdaterError::UpdatesDisabledByPolicy(format!(
                    "updates_disabled is true in '{}'",
                    path.display()
                )));
            }
            if let Some(ref pinned_raw) = policy.pinned_channel {
                effective_channel = ReleaseChannel::parse(pinned_raw)?;
            }
            if let Some(ref base) = policy.custom_update_base_url {
                required_base_url = Some(base.as_str());
            }
        }
        PolicyLoadOutcome::Absent => {}
    }

    enforce_channel_entitlement(effective_channel, entitlement, now_unix_secs())?;

    if manifest.waylode.schema != 1 {
        return Err(UpdaterError::InvalidManifestJson(format!(
            "unsupported waylode manifest schema {}",
            manifest.waylode.schema
        )));
    }
    if manifest.waylode.rollout.percent > 100 {
        return Err(UpdaterError::InvalidManifestJson(format!(
            "invalid rollout percent {}",
            manifest.waylode.rollout.percent
        )));
    }

    let manifest_channel = ReleaseChannel::parse(&manifest.waylode.channel)?;
    if !effective_channel.accepts(manifest_channel) {
        return Err(UpdaterError::ChannelMismatch {
            subscribed: effective_channel,
            manifest: manifest_channel,
        });
    }

    let meta_bytes = base64::engine::general_purpose::STANDARD
        .decode(manifest.waylode.meta.trim())
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid waylode.meta base64: {e}")))?;
    let expected_meta_file = format!("Waylode_{}_update-meta.json", manifest.version.trim());
    verify_minisign_signature_box_with_keyring(
        keyring,
        &manifest.waylode.meta_sig,
        Some(&meta_bytes),
        &expected_meta_file,
        manifest.version.trim(),
    )?;

    let meta: SignedUpdateMeta = serde_json::from_slice(&meta_bytes).map_err(|e| {
        UpdaterError::InvalidManifestJson(format!("invalid waylode.meta JSON: {e}"))
    })?;
    if meta.schema != 1 {
        return Err(UpdaterError::InvalidManifestJson(format!(
            "unsupported signed meta schema {}",
            meta.schema
        )));
    }
    if meta.version.trim() != manifest.version.trim() {
        return Err(UpdaterError::InvalidSignature(format!(
            "signed meta version '{}' disagrees with manifest version '{}'",
            meta.version, manifest.version
        )));
    }
    if !meta
        .channels
        .iter()
        .any(|c| ReleaseChannel::parse(c).ok() == Some(effective_channel))
    {
        return Err(UpdaterError::ChannelMismatch {
            subscribed: effective_channel,
            manifest: manifest_channel,
        });
    }

    let actual_notes_sha = sha256_hex(manifest.notes.as_bytes());
    if actual_notes_sha != meta.notes_sha256.trim().to_ascii_lowercase() {
        return Err(UpdaterError::InvalidSignature(
            "manifest notes SHA-256 does not match signed waylode.meta.notes_sha256".into(),
        ));
    }

    let env_broker = configured_broker_origin();
    let effective_broker = env_broker.as_deref();
    let notes_url = resolve_and_verify_notes_url(
        &manifest.waylode.notes_url,
        &meta,
        effective_channel,
        required_base_url,
        effective_broker,
    )?;

    let current = SemVer::parse(current_version)?;
    let candidate = SemVer::parse(&manifest.version)?;
    if candidate < current
        && !downgrade_policy.allows(current_channel.track(), effective_channel.track())
    {
        return Err(UpdaterError::DowngradeRefused {
            current: current_version.to_string(),
            candidate: manifest.version.clone(),
        });
    }
    if candidate == current && current_channel.track() == effective_channel.track() {
        return Ok(PreflightDecision::UpToDate {
            current: current_version.to_string(),
            latest: manifest.version.trim().to_string(),
        });
    }

    let (url, signature, sha256, file_name) =
        if let Some(platform) = manifest.platforms.get(platform_key) {
            let signed_platform = meta.platforms.get(platform_key).ok_or_else(|| {
                UpdaterError::InvalidSignature(format!(
                    "signed waylode.meta does not pin platform '{platform_key}'"
                ))
            })?;
            let sha256 = signed_platform.sha256.trim().to_ascii_lowercase();
            if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(UpdaterError::InvalidSha256(signed_platform.sha256.clone()));
            }
            let url = validate_updater_url(
                &platform.url,
                effective_channel,
                required_base_url,
                effective_broker,
            )?;
            verify_minisign_signature_box_with_keyring(
                keyring,
                &platform.signature,
                None,
                &signed_platform.file,
                manifest.version.trim(),
            )?;
            (
                url,
                platform.signature.clone(),
                sha256,
                signed_platform.file.clone(),
            )
        } else if let Some(arch) = headless_suite_arch_for_platform(platform_key) {
            let (lock_url, _) = suite_lockfile_urls(
                manifest.version.trim(),
                effective_channel,
                required_base_url,
                effective_broker,
            )?;
            let expected_asset = headless_suite_archive_name(manifest.version.trim(), arch)
                .ok_or_else(|| {
                    UpdaterError::InvalidManifestJson(format!(
                        "manifest does not provide an updater entry for platform '{platform_key}'"
                    ))
                })?;
            (lock_url, String::new(), String::new(), expected_asset)
        } else {
            return Err(UpdaterError::InvalidManifestJson(format!(
                "manifest does not provide an updater entry for platform '{platform_key}'"
            )));
        };

    if manifest.waylode.halted && !manual {
        return Ok(PreflightDecision::Halted {
            version: manifest.version.trim().to_string(),
            reason: manifest.waylode.halt_reason.clone(),
        });
    }
    if !manual {
        let bucket = rollout_bucket(install_id, manifest.version.trim());
        if bucket >= manifest.waylode.rollout.percent {
            return Ok(PreflightDecision::DeferredRollout {
                version: manifest.version.trim().to_string(),
                bucket,
                rollout_percent: manifest.waylode.rollout.percent,
            });
        }
    }

    Ok(PreflightDecision::Eligible(VerifiedUpdaterTarget {
        version: manifest.version.trim().to_string(),
        channel: manifest_channel,
        platform: platform_key.to_string(),
        url,
        signature,
        sha256,
        file_name,
        notes_url,
        critical: meta.critical,
    }))
}

/// Keyring-aware wrapper over [`preflight_verify_channel_manifest_with_options`].
#[allow(clippy::too_many_arguments)]
pub fn preflight_verify_channel_manifest_with_keyring(
    manifest: &ChannelManifest,
    current_version: &str,
    subscribed_channel: ReleaseChannel,
    platform_key: &str,
    install_id: &str,
    manual: bool,
    keyring: &UpdaterKeyring,
    outcome: &PolicyLoadOutcome,
) -> Result<PreflightDecision, UpdaterError> {
    preflight_verify_channel_manifest_with_options(
        manifest,
        current_version,
        subscribed_channel,
        subscribed_channel,
        platform_key,
        install_id,
        manual,
        keyring,
        outcome,
        &LabsEntitlementState::Entitled {
            subject: None,
            expires_at_unix: None,
        },
        DowngradePolicy::Disallow,
    )
}

/// Backward-compatible wrapper over [`preflight_verify_channel_manifest_with_options`].
#[allow(clippy::too_many_arguments)]
pub fn preflight_verify_channel_manifest(
    manifest: &ChannelManifest,
    current_version: &str,
    subscribed_channel: ReleaseChannel,
    platform_key: &str,
    install_id: &str,
    manual: bool,
    encoded_pubkey: &str,
    outcome: &PolicyLoadOutcome,
) -> Result<PreflightDecision, UpdaterError> {
    let keyring = UpdaterKeyring::from_verification_key(encoded_pubkey);
    preflight_verify_channel_manifest_with_keyring(
        manifest,
        current_version,
        subscribed_channel,
        platform_key,
        install_id,
        manual,
        &keyring,
        outcome,
    )
}

/// Dual-layer verification gate using an [`UpdaterKeyring`] (`active` + `next`
/// rotation keys).
#[allow(clippy::too_many_arguments)]
pub fn verify_dual_layer_update_with_keyring(
    manifest: &ChannelManifest,
    current_version: &str,
    subscribed_channel: ReleaseChannel,
    platform_key: &str,
    install_id: &str,
    manual: bool,
    keyring: &UpdaterKeyring,
    outcome: &PolicyLoadOutcome,
    payload_verifier: &dyn Fn(&VerifiedUpdaterTarget) -> Result<(), String>,
) -> Result<VerifiedUpdaterTarget, DualLayerError> {
    let decision = preflight_verify_channel_manifest_with_keyring(
        manifest,
        current_version,
        subscribed_channel,
        platform_key,
        install_id,
        manual,
        keyring,
        outcome,
    )
    .map_err(DualLayerError::Preflight)?;

    match decision {
        PreflightDecision::Eligible(target) => {
            payload_verifier(&target).map_err(DualLayerError::PluginVerificationFailed)?;
            Ok(target)
        }
        other => Err(DualLayerError::NotEligible(Box::new(other))),
    }
}

/// Dual-layer verification gate: runs [`preflight_verify_channel_manifest`]
/// first, then hands the pinned [`VerifiedUpdaterTarget`] to the custom payload
/// minisign verifier callback. Rejects if EITHER layer fails.
#[allow(clippy::too_many_arguments)]
pub fn verify_dual_layer_update(
    manifest: &ChannelManifest,
    current_version: &str,
    subscribed_channel: ReleaseChannel,
    platform_key: &str,
    install_id: &str,
    manual: bool,
    encoded_pubkey: &str,
    outcome: &PolicyLoadOutcome,
    payload_verifier: &dyn Fn(&VerifiedUpdaterTarget) -> Result<(), String>,
) -> Result<VerifiedUpdaterTarget, DualLayerError> {
    let keyring = UpdaterKeyring::from_verification_key(encoded_pubkey);
    verify_dual_layer_update_with_keyring(
        manifest,
        current_version,
        subscribed_channel,
        platform_key,
        install_id,
        manual,
        &keyring,
        outcome,
        payload_verifier,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn test_keypair() -> (SigningKey, [u8; 32]) {
        let signing = SigningKey::from_bytes(&[7u8; 32]);
        let verifying = signing.verifying_key().to_bytes();
        (signing, verifying)
    }

    fn signed_manifest(
        signing: &SigningKey,
        version: &str,
        channel: ReleaseChannel,
        url: &str,
    ) -> UpdateManifest {
        let mut manifest = UpdateManifest {
            version: version.to_string(),
            channel,
            sha256: "ab".repeat(32),
            signature: String::new(),
            url: url.to_string(),
            target: Some("aarch64-apple-darwin".to_string()),
            notes_url: Some("https://github.com/bharathvbcr/WayLode/releases".to_string()),
            pub_date: Some("2026-11-26T00:00:00Z".to_string()),
        };
        let payload = canonical_manifest_payload(&manifest);
        let sig = signing.sign(&payload);
        manifest.signature = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
        manifest
    }

    #[test]
    fn compiled_pubkey_is_production_non_placeholder_and_matches_embedded() {
        let pubkey = compiled_updater_pubkey().expect("compiled production pubkey");
        assert_eq!(pubkey, EMBEDDED_UPDATER_PUBKEY);
        let (key_id, _) = parse_minisign_pubkey(&pubkey).unwrap();
        assert_ne!(key_id, PLACEHOLDER_KEY_ID_BE);
        assert_ne!(key_id, PLACEHOLDER_KEY_ID_LE);

        // Synthetic WAYLODE1 key must be rejected by production guard.
        let placeholder = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDU3NDE1OTRDNEY0NDQ1MzEKUldSWFFWbE1UMFJGTVEwZnhUQTBFZW5lbUNiSFpyRFVxMjd6Q0c2NjgrUnFWYTRVb0NLNlRjamYK";
        assert!(assert_not_placeholder_pubkey(placeholder).is_err());
    }

    /// The trust root is the owner's key, 134CAE792A6B5409, and nothing else:
    /// the private half is what CI signs with, so any other key here makes
    /// every genuine update fail verification. Bot-generated keys have been
    /// merged over it before; this names the key so that cannot pass silently.
    #[test]
    fn the_trust_root_is_the_owners_release_key() {
        const OWNER_KEY_ID: u64 = 0x134C_AE79_2A6B_5409;
        let (key_id, _) = parse_minisign_pubkey(EMBEDDED_UPDATER_PUBKEY).unwrap();
        // minisign prints a key id as the little-endian u64 of its 8 bytes.
        assert_eq!(u64::from_le_bytes(key_id), OWNER_KEY_ID);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(EMBEDDED_UPDATER_PUBKEY)
            .unwrap();
        let text = String::from_utf8(decoded).unwrap();
        assert_eq!(
            text.lines().next(),
            Some("untrusted comment: minisign public key: 134CAE792A6B5409"),
            "the comment line must name the same key as its body"
        );
        assert_eq!(compiled_updater_pubkey().unwrap(), EMBEDDED_UPDATER_PUBKEY);
    }

    #[test]
    fn blake2b_512_matches_rfc_7693_abc_vector() {
        let digest = blake2b_512(b"abc");
        let mut hex = String::with_capacity(128);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{b:02x}");
        }
        assert_eq!(
            hex,
            "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d1\
             7d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"
        );
    }

    #[test]
    fn channel_persists_with_0600_and_refuses_symlinks() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("channel.json");

        assert_eq!(load_channel_from(&path).unwrap(), ReleaseChannel::OssStable);
        save_channel_to(&path, ReleaseChannel::LabsStable).unwrap();
        assert_eq!(
            load_channel_from(&path).unwrap(),
            ReleaseChannel::LabsStable
        );
        assert_eq!(
            ReleaseChannel::parse("preview").unwrap(),
            ReleaseChannel::LabsStable
        );
        assert_eq!(
            ReleaseChannel::parse("oss-beta").unwrap(),
            ReleaseChannel::OssBeta
        );
        assert_eq!(
            ReleaseChannel::parse("labs-beta").unwrap(),
            ReleaseChannel::LabsBeta
        );

        std::fs::write(&path, "{\"channel\":\"preview\"}\n").unwrap();
        assert_eq!(
            load_channel_from(&path).unwrap(),
            ReleaseChannel::LabsStable
        );

        save_channel_to(&path, ReleaseChannel::LabsStable).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "channel file must be 0600");

            let symlink_path = dir.path().join("channel-link.json");
            std::os::unix::fs::symlink(&path, &symlink_path).unwrap();
            assert!(load_channel_from(&symlink_path).is_err());
            assert!(save_channel_to(&symlink_path, ReleaseChannel::OssStable).is_err());
        }
    }

    #[test]
    fn installer_persisted_oss_channels_parse_without_labs_entitlement() {
        let oss_stable = ReleaseChannel::parse("oss-stable").expect("oss-stable must parse");
        assert_eq!(oss_stable, ReleaseChannel::OssStable);
        assert!(!oss_stable.requires_labs_entitlement());

        let oss_beta = ReleaseChannel::parse("oss-beta").expect("oss-beta must parse");
        assert_eq!(oss_beta, ReleaseChannel::OssBeta);
        assert!(!oss_beta.requires_labs_entitlement());

        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("channel.json");
        std::fs::write(&path, "{\"channel\":\"oss-stable\"}\n").unwrap();
        let loaded_stable = load_channel_from(&path).expect("load oss-stable channel.json");
        assert_eq!(loaded_stable, ReleaseChannel::OssStable);
        assert!(!loaded_stable.requires_labs_entitlement());

        std::fs::write(&path, "{\"channel\":\"oss-beta\"}\n").unwrap();
        let loaded_beta = load_channel_from(&path).expect("load oss-beta channel.json");
        assert_eq!(loaded_beta, ReleaseChannel::OssBeta);
        assert!(!loaded_beta.requires_labs_entitlement());

        // Windows PowerShell 5.1 writes UTF-8 with a byte-order mark.
        std::fs::write(&path, "\u{feff}{\"channel\":\"oss-beta\"}\r\n").unwrap();
        assert_eq!(
            load_channel_from(&path).expect("load a channel.json with a byte-order mark"),
            ReleaseChannel::OssBeta
        );
    }

    #[test]
    fn validates_signed_https_manifest_and_rejects_tampering_downgrades_and_http() {
        let (signing, verifying) = test_keypair();
        let manifest = signed_manifest(
            &signing,
            "0.2.0-labs.2",
            ReleaseChannel::LabsStable,
            "https://github.com/bharathvbcr/WayLode/releases/download/labs-0.2.0-labs.2/Waylode.dmg",
        );
        let json = serde_json::to_string(&manifest).unwrap();

        let ok = validate_manifest_json(
            &json,
            "0.2.0-labs.1",
            ReleaseChannel::LabsStable,
            &verifying,
        )
        .expect("valid signed labs manifest");
        assert!(ok.signature_verified);
        assert_eq!(ok.version, "0.2.0-labs.2");

        assert!(matches!(
            validate_manifest_json(&json, "0.2.0-labs.1", ReleaseChannel::OssStable, &verifying),
            Err(UpdaterError::ChannelMismatch { .. })
        ));

        let mut tampered = manifest.clone();
        tampered.sha256 = "cd".repeat(32);
        assert!(matches!(
            validate_manifest(
                &tampered,
                "0.2.0-labs.1",
                ReleaseChannel::LabsStable,
                &verifying
            ),
            Err(UpdaterError::InvalidSignature(_))
        ));

        let http_manifest = signed_manifest(
            &signing,
            "0.3.0",
            ReleaseChannel::OssStable,
            "http://example.com/waylode.dmg",
        );
        assert!(matches!(
            validate_manifest(
                &http_manifest,
                "0.2.0",
                ReleaseChannel::OssStable,
                &verifying
            ),
            Err(UpdaterError::InsecureUrl(_))
        ));

        let older = signed_manifest(
            &signing,
            "0.1.9",
            ReleaseChannel::OssStable,
            "https://github.com/bharathvbcr/WayLode/releases/download/v0.1.9/Waylode.dmg",
        );
        assert!(matches!(
            validate_manifest(&older, "0.2.0", ReleaseChannel::OssStable, &verifying),
            Err(UpdaterError::DowngradeRefused { .. })
        ));
    }

    #[test]
    fn busy_gated_readiness_defers_while_leases_or_agents_active_but_allows_ptyd_terminals() {
        let update = ValidatedUpdate {
            version: "0.3.0".to_string(),
            channel: ReleaseChannel::OssStable,
            sha256: "ab".repeat(32),
            url: "https://github.com/bharathvbcr/WayLode/releases/download/v0.3.0/Waylode.dmg"
                .to_string(),
            signature_verified: true,
        };

        let busy = evaluate_update_readiness(
            &update,
            &BusyWorkloadSnapshot {
                active_build_leases: 2,
                active_agent_runs: 1,
                active_git_mutations: 0,
                ptyd_preserved_terminals: 4,
            },
        );
        assert!(!busy.ready_to_restart);
        assert_eq!(busy.status, "deferred_busy");
        assert_eq!(busy.defer_reasons.len(), 2);
        assert!(busy.terminals_preserved_by_ptyd);
        assert!(busy.ptyd_note.contains("waylode-ptyd"));

        let idle_with_terminals = evaluate_update_readiness(
            &update,
            &BusyWorkloadSnapshot {
                active_build_leases: 0,
                active_agent_runs: 0,
                active_git_mutations: 0,
                ptyd_preserved_terminals: 5,
            },
        );
        assert!(idle_with_terminals.ready_to_restart);
        assert_eq!(idle_with_terminals.status, "ready");
        assert!(idle_with_terminals.defer_reasons.is_empty());
        assert!(idle_with_terminals.ptyd_note.contains("5 live terminal"));
    }

    #[test]
    fn enterprise_policy_pins_channel_blocks_writes_and_disables_updates() {
        let dir = tempfile::tempdir().expect("temp dir");
        let channel_path = dir.path().join("channel.json");
        save_channel_to(&channel_path, ReleaseChannel::LabsStable).unwrap();

        let pinned_outcome = PolicyLoadOutcome::Loaded {
            policy: crate::enterprise_policy::EnterprisePolicy {
                updates_disabled: Some(false),
                pinned_channel: Some("oss-stable".to_string()),
                custom_update_base_url: Some("https://updates.corp.example/waylode".to_string()),
                ..Default::default()
            },
            path: std::path::PathBuf::from("/etc/waylode/policy.json"),
        };

        assert_eq!(
            load_channel_with_policy(&channel_path, &pinned_outcome).unwrap(),
            ReleaseChannel::OssStable
        );

        assert!(matches!(
            save_channel_with_policy(&channel_path, ReleaseChannel::LabsStable, &pinned_outcome),
            Err(UpdaterError::ChannelLockedByPolicy { .. })
        ));

        assert!(save_channel_with_policy(
            &channel_path,
            ReleaseChannel::OssStable,
            &pinned_outcome
        )
        .is_ok());

        let (signing, verifying) = test_keypair();
        let github_manifest = signed_manifest(
            &signing,
            "0.3.0",
            ReleaseChannel::OssStable,
            "https://github.com/bharathvbcr/WayLode/releases/download/v0.3.0/Waylode.dmg",
        );
        assert!(matches!(
            validate_manifest_with_policy(
                &github_manifest,
                "0.2.0",
                ReleaseChannel::OssStable,
                &verifying,
                &pinned_outcome,
            ),
            Err(UpdaterError::CustomUpdateUrlMismatch { .. })
        ));

        let corp_manifest = signed_manifest(
            &signing,
            "0.3.0",
            ReleaseChannel::OssStable,
            "https://updates.corp.example/waylode/v0.3.0/Waylode.dmg",
        );
        let validated = validate_manifest_with_policy(
            &corp_manifest,
            "0.2.0",
            ReleaseChannel::OssStable,
            &verifying,
            &pinned_outcome,
        )
        .expect("corp mirror manifest should validate");
        assert_eq!(validated.version, "0.3.0");

        let disabled_outcome = PolicyLoadOutcome::Loaded {
            policy: crate::enterprise_policy::EnterprisePolicy {
                updates_disabled: Some(true),
                ..Default::default()
            },
            path: std::path::PathBuf::from("/etc/waylode/policy.json"),
        };
        assert!(matches!(
            validate_manifest_with_policy(
                &corp_manifest,
                "0.2.0",
                ReleaseChannel::OssStable,
                &verifying,
                &disabled_outcome,
            ),
            Err(UpdaterError::UpdatesDisabledByPolicy(_))
        ));
        let readiness = evaluate_update_readiness_with_policy(
            &validated,
            &BusyWorkloadSnapshot::default(),
            &disabled_outcome,
        );
        assert!(!readiness.ready_to_restart);
        assert_eq!(readiness.status, "disabled_by_policy");

        let rejected_outcome = PolicyLoadOutcome::Rejected {
            path: std::path::PathBuf::from("/etc/waylode/policy.json"),
            reason: "policy.json is world-writable".to_string(),
        };
        assert!(matches!(
            save_channel_with_policy(&channel_path, ReleaseChannel::OssStable, &rejected_outcome),
            Err(UpdaterError::ChannelLockedByPolicy { .. })
        ));
        assert!(matches!(
            validate_manifest_with_policy(
                &corp_manifest,
                "0.2.0",
                ReleaseChannel::OssStable,
                &verifying,
                &rejected_outcome,
            ),
            Err(UpdaterError::UpdatesDisabledByPolicy(_))
        ));
        let rejected_readiness = evaluate_update_readiness_with_policy(
            &validated,
            &BusyWorkloadSnapshot::default(),
            &rejected_outcome,
        );
        assert!(!rejected_readiness.ready_to_restart);
        assert_eq!(rejected_readiness.status, "disabled_by_policy");

        assert_eq!(
            load_channel_with_policy(&channel_path, &PolicyLoadOutcome::Absent).unwrap(),
            ReleaseChannel::LabsStable
        );
    }

    fn test_minisign_keypair(seed: [u8; 32], key_id: [u8; 8]) -> (SigningKey, String) {
        let signing = SigningKey::from_bytes(&seed);
        let mut raw_pub = Vec::with_capacity(42);
        raw_pub.extend_from_slice(b"Ed");
        raw_pub.extend_from_slice(&key_id);
        raw_pub.extend_from_slice(&signing.verifying_key().to_bytes());
        let pub_b64 = base64::engine::general_purpose::STANDARD.encode(&raw_pub);
        let key_file = format!("untrusted comment: minisign public key: test\n{pub_b64}\n");
        let encoded_pubkey = base64::engine::general_purpose::STANDARD.encode(key_file.as_bytes());
        (signing, encoded_pubkey)
    }

    fn test_minisign_sign(
        signing: &SigningKey,
        key_id: [u8; 8],
        content: &[u8],
        file_name: &str,
        version: &str,
    ) -> String {
        let sig = signing.sign(content);
        let sig_bytes = sig.to_bytes();
        let mut body = Vec::with_capacity(74);
        body.extend_from_slice(b"Ed");
        body.extend_from_slice(&key_id);
        body.extend_from_slice(&sig_bytes);
        let body_b64 = base64::engine::general_purpose::STANDARD.encode(&body);

        let trusted = format!("timestamp:1700000000\tfile:{file_name}\tversion:{version}");
        let mut global_msg = Vec::with_capacity(sig_bytes.len() + trusted.len());
        global_msg.extend_from_slice(&sig_bytes);
        global_msg.extend_from_slice(trusted.as_bytes());
        let global_sig = signing.sign(&global_msg);
        let global_b64 = base64::engine::general_purpose::STANDARD.encode(global_sig.to_bytes());

        let box_text = format!(
            "untrusted comment: signature from test\n{body_b64}\ntrusted comment: {trusted}\n{global_b64}\n"
        );
        base64::engine::general_purpose::STANDARD.encode(box_text.as_bytes())
    }

    #[allow(clippy::too_many_arguments)]
    fn test_signed_channel_manifest_json(
        signing: &SigningKey,
        key_id: [u8; 8],
        version: &str,
        channel: &str,
        eligible_channels: &[&str],
        base_url: &str,
        halted: bool,
        rollout_percent: u8,
    ) -> String {
        let notes = format!("Waylode {version} release notes");
        let installer_name = format!("Waylode_{version}_amd64.AppImage");
        let installer_bytes = format!("signed-installer-payload-{version}");
        let installer_sha = sha256_hex(installer_bytes.as_bytes());
        let installer_sig = test_minisign_sign(
            signing,
            key_id,
            installer_bytes.as_bytes(),
            &installer_name,
            version,
        );

        let mut meta_platforms = BTreeMap::new();
        meta_platforms.insert(
            "linux-x86_64-appimage".to_string(),
            SignedPlatformHash {
                file: installer_name.clone(),
                sha256: installer_sha,
            },
        );

        let meta = SignedUpdateMeta {
            schema: 1,
            version: version.to_string(),
            channels: eligible_channels.iter().map(|s| s.to_string()).collect(),
            min_supported: None,
            critical: false,
            notes_sha256: sha256_hex(notes.as_bytes()),
            notes_url: Some(format!("{base_url}/releases/tag/v{version}")),
            platforms: meta_platforms,
        };
        let meta_text = serde_json::to_string_pretty(&meta).unwrap();
        let meta_name = format!("Waylode_{version}_update-meta.json");
        let meta_sig =
            test_minisign_sign(signing, key_id, meta_text.as_bytes(), &meta_name, version);

        let mut platforms = BTreeMap::new();
        platforms.insert(
            "linux-x86_64-appimage".to_string(),
            PlatformTarget {
                url: format!("{base_url}/releases/download/v{version}/{installer_name}"),
                signature: installer_sig,
            },
        );

        let manifest = ChannelManifest {
            version: version.to_string(),
            notes,
            pub_date: "2026-12-19T00:00:00Z".to_string(),
            platforms,
            waylode: WaylodeManifestBlock {
                schema: 1,
                channel: channel.to_string(),
                halted,
                halt_reason: String::new(),
                rollout: RolloutConfig {
                    percent: rollout_percent,
                },
                notes_url: format!("{base_url}/releases/tag/v{version}"),
                meta: base64::engine::general_purpose::STANDARD.encode(meta_text.as_bytes()),
                meta_sig,
            },
        };
        serde_json::to_string(&manifest).unwrap()
    }

    #[test]
    fn keyring_rotation_accepts_active_and_next_keys_and_rejects_placeholder() {
        let (active_sk, active_pub) = test_minisign_keypair([0x31; 32], *b"ACTVKEY1");
        let (next_sk, next_pub) = test_minisign_keypair([0x32; 32], *b"NEXTKEY2");
        let (rogue_sk, _rogue_pub) = test_minisign_keypair([0x33; 32], *b"ROGUEKEY");

        let keyring = UpdaterKeyring::new(&active_pub, Some(next_pub.clone()))
            .expect("valid active + next keyring");

        let payload = b"waylode-signed-rotation-payload";
        let active_sig = test_minisign_sign(
            &active_sk,
            *b"ACTVKEY1",
            payload,
            "Waylode_0.4.0.AppImage",
            "0.4.0",
        );
        let next_sig = test_minisign_sign(
            &next_sk,
            *b"NEXTKEY2",
            payload,
            "Waylode_0.4.0.AppImage",
            "0.4.0",
        );
        let rogue_sig = test_minisign_sign(
            &rogue_sk,
            *b"ROGUEKEY",
            payload,
            "Waylode_0.4.0.AppImage",
            "0.4.0",
        );

        verify_minisign_signature_with_keyring(
            &keyring,
            &active_sig,
            payload,
            "Waylode_0.4.0.AppImage",
            "0.4.0",
        )
        .expect("active key must verify");
        verify_minisign_signature_with_keyring(
            &keyring,
            &next_sig,
            payload,
            "Waylode_0.4.0.AppImage",
            "0.4.0",
        )
        .expect("next rotation key must verify");
        assert!(matches!(
            verify_minisign_signature_with_keyring(
                &keyring,
                &rogue_sig,
                payload,
                "Waylode_0.4.0.AppImage",
                "0.4.0",
            ),
            Err(UpdaterError::InvalidSignature(_))
        ));

        // Synthetic WAYLODE1 key must be rejected in both active and next slots.
        let placeholder = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDU3NDE1OTRDNEY0NDQ1MzEKUldSWFFWbE1UMFJGTVEwZnhUQTBFZW5lbUNiSFpyRFVxMjd6Q0c2NjgrUnFWYTRVb0NLNlRjamYK";
        assert!(matches!(
            UpdaterKeyring::new(placeholder, None),
            Err(UpdaterError::InvalidSignature(_))
        ));
        assert!(matches!(
            UpdaterKeyring::new(&active_pub, Some(placeholder.to_string())),
            Err(UpdaterError::InvalidSignature(_))
        ));
    }

    #[test]
    fn compiled_updater_endpoints_and_keyring_are_valid_https() {
        let keyring = compiled_updater_keyring().expect("compiled keyring must be valid");
        assert_eq!(keyring.active, EMBEDDED_UPDATER_PUBKEY);
        assert_eq!(
            keyring.next.as_deref(),
            EMBEDDED_UPDATER_NEXT_PUBKEY,
            "bridge keyring must expose EMBEDDED_UPDATER_NEXT_PUBKEY"
        );
        let next_key = keyring
            .next
            .as_deref()
            .expect("peer Labs public key must be configured in nextPubkey");
        let (labs_key_id, _) = parse_minisign_pubkey(next_key).expect("peer Labs pubkey parses");
        assert_eq!(u64::from_le_bytes(labs_key_id), 0x6B37_F0E1_3B68_AD97);
        assert_eq!(REPOSITORY_URL, "https://github.com/bharathvbcr/WayLode");
        let endpoints = compiled_updater_endpoints().expect("compiled endpoints must be valid");
        assert_eq!(endpoints.len(), 4);
        for url in &endpoints {
            assert!(
                url.starts_with(
                    "https://github.com/bharathvbcr/WayLode/releases/download/update-channels/"
                ),
                "endpoint must target the canonical release repository: {url}"
            );
        }
    }

    #[test]
    fn labs_entitlement_token_verifier_validates_signatures_expiry_and_revocation() {
        use ed25519_dalek::{Signer, SigningKey};

        let signing_key = SigningKey::from_bytes(&[0x33; 32]);
        let verifying_key = signing_key.verifying_key();
        let wrong_key = SigningKey::from_bytes(&[0x44; 32]).verifying_key();
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;

        let make_token = |alg: &str, claims: &LabsEntitlementTokenClaims, sk: &SigningKey| {
            let header = b64.encode(format!(r#"{{"alg":"{alg}","typ":"JWT"}}"#).as_bytes());
            let payload = b64.encode(serde_json::to_vec(claims).unwrap());
            let signing_input = format!("{header}.{payload}");
            let sig = sk.sign(signing_input.as_bytes());
            format!("{signing_input}.{}", b64.encode(sig.to_bytes()))
        };

        let now = 1_760_000_000u64;
        let valid_claims = LabsEntitlementTokenClaims {
            sub: "acct_1234567890abcdef".to_string(),
            labs: true,
            iat: now - 60,
            exp: now + 3600,
            revoked: false,
        };
        let valid_token = make_token("EdDSA", &valid_claims, &signing_key);
        assert_eq!(
            verify_labs_entitlement_token_with_keys(&valid_token, &[verifying_key], now),
            LabsEntitlementState::Entitled {
                subject: Some("acct_1234567890abcdef".to_string()),
                expires_at_unix: Some(now + 3600),
            }
        );

        // Wrong key fails closed.
        assert!(matches!(
            verify_labs_entitlement_token_with_keys(&valid_token, &[wrong_key], now),
            LabsEntitlementState::NotEntitled { .. }
        ));

        // alg=none fails closed.
        let none_token = make_token("none", &valid_claims, &signing_key);
        assert!(matches!(
            verify_labs_entitlement_token_with_keys(&none_token, &[verifying_key], now),
            LabsEntitlementState::NotEntitled { .. }
        ));

        // Expired token fails closed.
        let expired_claims = LabsEntitlementTokenClaims {
            exp: now - 1,
            iat: now - 3600,
            ..valid_claims.clone()
        };
        let expired_token = make_token("EdDSA", &expired_claims, &signing_key);
        assert!(matches!(
            verify_labs_entitlement_token_with_keys(&expired_token, &[verifying_key], now),
            LabsEntitlementState::NotEntitled { .. }
        ));

        // Revoked token returns Revoked so Labs->OSS downgrade can trigger.
        let revoked_claims = LabsEntitlementTokenClaims {
            revoked: true,
            ..valid_claims
        };
        let revoked_token = make_token("EdDSA", &revoked_claims, &signing_key);
        assert!(matches!(
            verify_labs_entitlement_token_with_keys(&revoked_token, &[verifying_key], now),
            LabsEntitlementState::Revoked { .. }
        ));

        // File loader reads regular token files and refuses symlinks.
        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(LABS_ENTITLEMENT_TOKEN_FILE);
        std::fs::write(&token_path, format!("{valid_token}\n")).unwrap();
        assert!(matches!(
            load_labs_entitlement_from_dir(dir.path(), &[verifying_key], now),
            LabsEntitlementState::Entitled { .. }
        ));

        #[cfg(unix)]
        {
            let link_dir = tempfile::tempdir().unwrap();
            let link_path = link_dir.path().join(LABS_ENTITLEMENT_TOKEN_FILE);
            std::os::unix::fs::symlink(&token_path, &link_path).unwrap();
            assert!(matches!(
                load_labs_entitlement_from_dir(link_dir.path(), &[verifying_key], now),
                LabsEntitlementState::NotEntitled { .. }
            ));
        }
    }

    #[test]
    fn updater_url_allowlist_permits_broker_for_labs_and_refuses_third_party_hosts() {
        let broker = Some("https://broker.example.test");
        assert!(validate_updater_url(
            "https://github.com/bharathvbcr/waylode-releases/releases/download/v0.3.0/Waylode.AppImage",
            ReleaseChannel::OssStable,
            None,
            broker,
        )
        .is_ok());
        assert!(validate_updater_url(
            "https://github.com/bharathvbcr/WayLode/releases/download/v0.3.0/Waylode.AppImage",
            ReleaseChannel::OssStable,
            None,
            broker,
        )
        .is_ok());
        // One address is trusted: neither the former name nor another spelling of it.
        for other in ["GitPulse", "Waylode", "waylode"] {
            let url = format!(
                "https://github.com/bharathvbcr/{other}/releases/download/v0.3.0/Waylode.AppImage"
            );
            assert!(matches!(
                validate_updater_url(&url, ReleaseChannel::OssStable, None, broker),
                Err(UpdaterError::InsecureUrl(_))
            ));
        }
        assert!(validate_updater_url(
            "https://broker.example.test/v1/updates/channels/labs-stable.json",
            ReleaseChannel::LabsStable,
            None,
            broker,
        )
        .is_ok());
        assert!(validate_updater_url(
            "https://broker.example.test/v1/updates/download/labs-0.3.0-labs.1/Waylode.AppImage?exp=9999999999&sub=u1&sig=abcd",
            ReleaseChannel::LabsStable,
            None,
            broker,
        )
        .is_ok());
        // OSS channel must not accept broker URLs or arbitrary third-party hosts.
        assert!(matches!(
            validate_updater_url(
                "https://broker.example.test/v1/updates/download/v0.3.0/Waylode.AppImage",
                ReleaseChannel::OssStable,
                None,
                broker,
            ),
            Err(UpdaterError::InsecureUrl(_))
        ));
        assert!(matches!(
            validate_updater_url(
                "https://evil.example/Waylode.AppImage",
                ReleaseChannel::LabsStable,
                None,
                broker,
            ),
            Err(UpdaterError::InsecureUrl(_))
        ));
    }

    #[test]
    fn broker_entitlement_response_maps_entitled_revoked_and_not_entitled() {
        assert!(matches!(
            parse_broker_entitlement_response(
                200,
                false,
                r#"{"state":"entitled","subject":"acct-1"}"#
            ),
            LabsEntitlementState::Entitled {
                subject: Some(ref s),
                ..
            } if s == "acct-1"
        ));
        assert!(matches!(
            parse_broker_entitlement_response(
                403,
                true,
                r#"{"state":"revoked","reason":"revoked by policy"}"#
            ),
            LabsEntitlementState::Revoked { .. }
        ));
        assert!(matches!(
            parse_broker_entitlement_response(
                403,
                false,
                r#"{"state":"not_entitled","reason":"no labs"}"#
            ),
            LabsEntitlementState::NotEntitled { .. }
        ));
        // 401 always fails closed to NotEntitled even if body were forged.
        assert!(matches!(
            parse_broker_entitlement_response(
                401,
                false,
                r#"{"state":"entitled","subject":"forged"}"#
            ),
            LabsEntitlementState::NotEntitled { .. }
        ));
    }

    #[test]
    fn automatic_downgrade_is_refused_while_explicit_labs_to_oss_succeeds() {
        let (sk, pub_b64) = test_minisign_keypair([0x44; 32], *b"DWNGRD01");
        let keyring = UpdaterKeyring::new(&pub_b64, None).expect("valid keyring");
        let manifest_json = test_signed_channel_manifest_json(
            &sk,
            *b"DWNGRD01",
            "0.2.0",
            "oss-stable",
            &["oss-stable"],
            "https://github.com/bharathvbcr/WayLode",
            false,
            100,
        );
        let entitlement = LabsEntitlementState::NotEntitled {
            reason: "oss".to_string(),
        };

        // Automatic check with UserConfirmed downgrade must still be refused.
        assert!(matches!(
            evaluate_channel_manifest_with_keyring(
                &manifest_json,
                "0.3.0-labs.1",
                ReleaseChannel::LabsStable,
                ReleaseChannel::OssStable,
                "linux-x86_64-appimage",
                &keyring,
                "install-1",
                ChannelCheckMode::Automatic,
                &PolicyLoadOutcome::Absent,
                &entitlement,
                DowngradePolicy::AllowLabsToOss {
                    reason: DowngradeReason::UserConfirmed,
                },
            ),
            Err(UpdaterError::DowngradeRefused { .. })
        ));

        // Explicit manual Labs-to-OSS switch succeeds.
        let decision = evaluate_channel_manifest_with_keyring(
            &manifest_json,
            "0.3.0-labs.1",
            ReleaseChannel::LabsStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            &keyring,
            "install-1",
            ChannelCheckMode::Manual,
            &PolicyLoadOutcome::Absent,
            &entitlement,
            DowngradePolicy::AllowLabsToOss {
                reason: DowngradeReason::UserConfirmed,
            },
        )
        .expect("explicit manual Labs-to-OSS downgrade must succeed");
        assert!(decision.is_downgrade);
        assert!(decision.offer_update);
    }

    #[test]
    fn only_the_headless_linux_suite_supports_self_swap() {
        assert_eq!(
            InstallKind::LinuxHeadlessSuite.as_str(),
            "linux_headless_suite"
        );
        assert!(InstallKind::LinuxHeadlessSuite.supports_self_swap());
        assert_eq!(
            InstallKind::from_install_method("linux_headless_suite"),
            InstallKind::LinuxHeadlessSuite
        );
        for refused in [
            InstallKind::MacOsAppBundle,
            InstallKind::MacOsTranslocated,
            InstallKind::WindowsNsis,
            InstallKind::WindowsMsi,
            InstallKind::LinuxAppImage,
            InstallKind::PackageManagedDeb,
            InstallKind::PackageManagedRpm,
            InstallKind::Unknown,
        ] {
            assert!(!refused.supports_self_swap(), "{refused:?}");
            assert_eq!(
                refused.require_self_swap(),
                Err(UpdaterError::UnsupportedInstallMethod(
                    refused.as_str().to_string()
                ))
            );
        }
    }

    #[test]
    fn detect_linux_install_method_classifies_headless_prefixes_and_verified_rpm_only() {
        let home = Path::new("/home/operator");
        // RPM-based host with no Waylode RPM package: /usr/local/bin, /opt, $HOME/.local/bin -> linux_headless_suite
        assert_eq!(
            detect_linux_install_method_with(
                None,
                false,
                true,
                false,
                Some(Path::new("/usr/local/bin/wl")),
                Some(home),
            ),
            "linux_headless_suite"
        );
        assert_eq!(
            detect_linux_install_method_with(
                None,
                false,
                true,
                false,
                Some(Path::new("/opt/waylode/bin/wl")),
                Some(home),
            ),
            "linux_headless_suite"
        );
        assert_eq!(
            detect_linux_install_method_with(
                None,
                false,
                true,
                false,
                Some(Path::new("/home/operator/.local/bin/wl")),
                Some(home),
            ),
            "linux_headless_suite"
        );
        // RPM-based host WITH verified Waylode RPM ownership -> linux_rpm
        assert_eq!(
            detect_linux_install_method_with(
                None,
                false,
                true,
                true,
                Some(Path::new("/usr/bin/waylode")),
                Some(home),
            ),
            "linux_rpm"
        );
        // AppImage and deb precedence preserved
        assert_eq!(
            detect_linux_install_method_with(
                Some("/tmp/Waylode.AppImage"),
                false,
                true,
                true,
                Some(Path::new("/usr/local/bin/wl")),
                Some(home),
            ),
            "linux_appimage"
        );
        assert_eq!(
            detect_linux_install_method_with(
                None,
                true,
                false,
                false,
                Some(Path::new("/usr/bin/waylode")),
                Some(home),
            ),
            "linux_deb"
        );
        // Arbitrary dev build path -> unknown
        assert_eq!(
            detect_linux_install_method_with(
                None,
                false,
                true,
                false,
                Some(Path::new("/workspace/target/debug/wl")),
                Some(home),
            ),
            "unknown"
        );
    }

    #[test]
    fn updater_target_for_selects_headless_linux_suite_targets() {
        assert_eq!(
            updater_target_for("linux", "x86_64", InstallKind::LinuxHeadlessSuite),
            "linux-x86_64-headless-suite"
        );
        assert_eq!(
            updater_target_for("linux", "aarch64", InstallKind::LinuxHeadlessSuite),
            "linux-aarch64-headless-suite"
        );
        assert_eq!(
            updater_target_for("linux", "x86_64", InstallKind::LinuxAppImage),
            "linux-x86_64-appimage"
        );
        assert_eq!(
            updater_target_for("linux", "aarch64", InstallKind::LinuxAppImage),
            "linux-aarch64-appimage"
        );
    }

    fn build_test_tar_gz(entries: &[(&str, u8, &[u8])]) -> Vec<u8> {
        let mut tar = Vec::new();
        for (name, typeflag, data) in entries {
            let mut header = [0u8; 512];
            let name_bytes = name.as_bytes();
            header[..name_bytes.len()].copy_from_slice(name_bytes);
            header[100..107].copy_from_slice(b"0000755");
            header[108..115].copy_from_slice(b"0000000");
            header[116..123].copy_from_slice(b"0000000");
            let size_oct = format!("{:011o}", data.len());
            header[124..135].copy_from_slice(size_oct.as_bytes());
            header[136..147].copy_from_slice(b"00000000000");
            header[148..156].fill(b' ');
            header[156] = *typeflag;
            header[257..263].copy_from_slice(b"ustar\0");
            header[263..265].copy_from_slice(b"00");
            let cksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
            let cksum_str = format!("{cksum:06o}\0 ");
            header[148..156].copy_from_slice(cksum_str.as_bytes());
            tar.extend_from_slice(&header);
            tar.extend_from_slice(data);
            let rem = data.len() % 512;
            if rem != 0 {
                tar.resize(tar.len() + (512 - rem), 0);
            }
        }
        tar.resize(tar.len() + 1024, 0);
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(&tar).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn extract_suite_tar_gz_safe_rejects_traversal_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();

        let traversal = build_test_tar_gz(&[("../evil", b'0', b"nope")]);
        assert!(matches!(
            extract_suite_tar_gz_safe(&traversal, dir.path()),
            Err(UpdaterError::StagingIo(_))
        ));

        let abs = build_test_tar_gz(&[("/etc/passwd", b'0', b"nope")]);
        assert!(matches!(
            extract_suite_tar_gz_safe(&abs, dir.path()),
            Err(UpdaterError::StagingIo(_))
        ));

        let symlink = build_test_tar_gz(&[("bin/wl", b'2', b"")]);
        assert!(matches!(
            extract_suite_tar_gz_safe(&symlink, dir.path()),
            Err(UpdaterError::SymlinkRefused(_))
        ));

        let valid = build_test_tar_gz(&[
            (
                "waylode-headless-v0.3.0/wl",
                b'0',
                b"#!/bin/sh\necho v0.3.0\n",
            ),
            (
                "waylode-headless-v0.3.0/wayloded",
                b'0',
                b"#!/bin/sh\necho d\n",
            ),
        ]);
        let names = extract_suite_tar_gz_safe(&valid, dir.path()).expect("valid tar.gz extracts");
        assert_eq!(names, vec!["wl".to_string(), "wayloded".to_string()]);
        assert!(dir.path().join("wl").is_file());
        assert!(dir.path().join("wayloded").is_file());
    }

    #[test]
    fn parse_and_validate_suite_lockfile_enforces_https_and_schema_parity() {
        let good_sha = "a1b2c3d4e5f60718293a4b5c6d7e8f90123456789abcdef0123456789abcdef0";
        // The schema numbers are fixed on purpose: the parser compares the
        // components with each other, not with the vendored crates.
        let valid_json = serde_json::json!({
            "schema_version": 1,
            "suite_version": "v0.3.0",
            "repo": "bharathvbcr/WayLode",
            "schemas": {
                "devmap_store_schema": 45,
                "dc_store_schema": 1,
                "workbench_schema": 1
            },
            "components": {
                "waylode": { "repo": "bharathvbcr/WayLode", "tag": "v0.3.0", "schemas": { "devmap_store_schema": 45, "dc_store_schema": 1, "workbench_schema": 1 } },
                "devcouncil": { "repo": "bharathvbcr/DevCouncil", "rev": "16e0926224bb537b1d18ffaee1f6bcc63293dc6a", "schemas": { "devmap_store_schema": 45, "dc_store_schema": 1, "workbench_schema": 1 } },
                "manvi": { "repo": "bharathvbcr/Manvi", "rev": "5260fa88a6c67c52204b2b6436bb780f1164a9aa", "schemas": { "devmap_store_schema": 45, "dc_store_schema": 1, "workbench_schema": 1 } }
            },
            "targets": {
                "x86_64-unknown-linux-musl": {
                    "assets": [{
                        "name": "waylode-suite-0.3.0-x86_64-unknown-linux-musl.tar.gz",
                        "url": "https://github.com/bharathvbcr/WayLode/releases/download/v0.3.0/waylode-suite-0.3.0-x86_64-unknown-linux-musl.tar.gz",
                        "sha256": good_sha,
                        "format": "tar.gz",
                        "binaries": ["wl", "wayloded"]
                    }]
                }
            }
        });
        let parsed = parse_and_validate_suite_lockfile(&valid_json.to_string())
            .expect("valid suite-lock.json must parse");
        assert_eq!(parsed.suite_version, "v0.3.0");

        let mut http_bad = valid_json.clone();
        http_bad["targets"]["x86_64-unknown-linux-musl"]["assets"][0]["url"] =
            serde_json::json!("http://example.com/archive.tar.gz");
        assert!(matches!(
            parse_and_validate_suite_lockfile(&http_bad.to_string()),
            Err(UpdaterError::InsecureUrl(_))
        ));

        let mut schema_bad = valid_json;
        schema_bad["components"]["manvi"]["schemas"]["workbench_schema"] = serde_json::json!(99);
        assert!(matches!(
            parse_and_validate_suite_lockfile(&schema_bad.to_string()),
            Err(UpdaterError::InvalidManifestJson(_))
        ));
    }

    #[test]
    fn desktop_only_manifest_evaluates_headless_suite_and_enforces_sig_halt_rollout_downgrade() {
        let key_id = *b"HEADTEST";
        let (sk, pub_b64) = test_minisign_keypair([0x41u8; 32], key_id);
        let keyring = UpdaterKeyring::new(&pub_b64, None).unwrap();
        let manifest_json = test_signed_channel_manifest_json(
            &sk,
            key_id,
            "0.3.0",
            "oss-stable",
            &["oss-stable"],
            "https://github.com/bharathvbcr/WayLode",
            false,
            100,
        );
        let parsed: ChannelManifest = serde_json::from_str(&manifest_json).unwrap();
        assert!(!parsed.platforms.contains_key("linux-x86_64-headless-suite"));
        assert!(!parsed
            .platforms
            .contains_key("linux-aarch64-headless-suite"));

        let not_entitled = LabsEntitlementState::NotEntitled {
            reason: String::new(),
        };

        let decision_x64 = evaluate_channel_manifest_with_keyring_and_broker(
            &manifest_json,
            "0.2.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-headless-suite",
            &keyring,
            "install-x64",
            ChannelCheckMode::Automatic,
            &PolicyLoadOutcome::Absent,
            &not_entitled,
            DowngradePolicy::Disallow,
            None,
        )
        .expect("desktop-only manifest must evaluate for x86_64 headless suite");
        assert!(decision_x64.offer_update);
        assert_eq!(
            decision_x64.installer_file,
            "waylode-suite-0.3.0-x86_64-unknown-linux-musl.tar.gz"
        );
        assert_eq!(
            decision_x64.validated.url,
            "https://github.com/bharathvbcr/WayLode/releases/download/v0.3.0/suite-lock.json"
        );
        assert!(decision_x64.validated.sha256.is_empty());

        let decision_arm64 = evaluate_channel_manifest_with_keyring_and_broker(
            &manifest_json,
            "0.2.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-aarch64-headless-suite",
            &keyring,
            "install-arm64",
            ChannelCheckMode::Automatic,
            &PolicyLoadOutcome::Absent,
            &not_entitled,
            DowngradePolicy::Disallow,
            None,
        )
        .expect("desktop-only manifest must evaluate for aarch64 headless suite");
        assert!(decision_arm64.offer_update);
        assert_eq!(
            decision_arm64.installer_file,
            "waylode-suite-0.3.0-aarch64-unknown-linux-musl.tar.gz"
        );

        // Non-headless desktop target missing from platforms must still fail with MissingPlatform.
        let missing_desktop = evaluate_channel_manifest_with_keyring_and_broker(
            &manifest_json,
            "0.2.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-aarch64-appimage",
            &keyring,
            "install-desk",
            ChannelCheckMode::Automatic,
            &PolicyLoadOutcome::Absent,
            &not_entitled,
            DowngradePolicy::Disallow,
            None,
        );
        assert!(matches!(
            missing_desktop,
            Err(UpdaterError::MissingPlatform(_))
        ));

        // Tampered meta_sig must fail closed.
        let mut tampered = parsed.clone();
        tampered.waylode.meta_sig = "invalid-signature".to_string();
        let tampered_json = serde_json::to_string(&tampered).unwrap();
        assert!(matches!(
            evaluate_channel_manifest_with_keyring_and_broker(
                &tampered_json,
                "0.2.0",
                ReleaseChannel::OssStable,
                ReleaseChannel::OssStable,
                "linux-x86_64-headless-suite",
                &keyring,
                "install-x64",
                ChannelCheckMode::Automatic,
                &PolicyLoadOutcome::Absent,
                &not_entitled,
                DowngradePolicy::Disallow,
                None,
            ),
            Err(UpdaterError::InvalidSignature(_))
        ));

        // Halted manifest must not offer update.
        let halted_json = test_signed_channel_manifest_json(
            &sk,
            key_id,
            "0.3.0",
            "oss-stable",
            &["oss-stable"],
            "https://github.com/bharathvbcr/WayLode",
            true,
            100,
        );
        let halted_decision = evaluate_channel_manifest_with_keyring_and_broker(
            &halted_json,
            "0.2.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-headless-suite",
            &keyring,
            "install-x64",
            ChannelCheckMode::Automatic,
            &PolicyLoadOutcome::Absent,
            &not_entitled,
            DowngradePolicy::Disallow,
            None,
        )
        .unwrap();
        assert!(halted_decision.halted);
        assert!(!halted_decision.offer_update);

        // Rollout 0% must defer update.
        let rollout0_json = test_signed_channel_manifest_json(
            &sk,
            key_id,
            "0.3.0",
            "oss-stable",
            &["oss-stable"],
            "https://github.com/bharathvbcr/WayLode",
            false,
            0,
        );
        let rollout0_decision = evaluate_channel_manifest_with_keyring_and_broker(
            &rollout0_json,
            "0.2.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-headless-suite",
            &keyring,
            "install-x64",
            ChannelCheckMode::Automatic,
            &PolicyLoadOutcome::Absent,
            &not_entitled,
            DowngradePolicy::Disallow,
            None,
        )
        .unwrap();
        assert_eq!(rollout0_decision.rollout_percent, 0);
        assert!(!rollout0_decision.offer_update);

        // Automatic downgrade must be refused.
        let downgrade = evaluate_channel_manifest_with_keyring_and_broker(
            &manifest_json,
            "0.4.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-headless-suite",
            &keyring,
            "install-x64",
            ChannelCheckMode::Automatic,
            &PolicyLoadOutcome::Absent,
            &not_entitled,
            DowngradePolicy::Disallow,
            None,
        );
        assert!(matches!(
            downgrade,
            Err(UpdaterError::DowngradeRefused { .. })
        ));
    }

    #[test]
    fn resolve_verified_suite_lockfile_asset_verifies_sigstore_identity_and_lockfile_contents() {
        let good_sha_x64 = "a1b2c3d4e5f60718293a4b5c6d7e8f90123456789abcdef0123456789abcdef0";
        let good_sha_arm = "b2c3d4e5f60718293a4b5c6d7e8f90123456789abcdef0123456789abcdef0a1";
        let valid_lock = serde_json::json!({
            "schema_version": 1,
            "suite_version": "v0.3.0",
            "repo": "bharathvbcr/WayLode",
            "schemas": {
                "devmap_store_schema": 45,
                "dc_store_schema": 1,
                "workbench_schema": 1
            },
            "components": {
                "waylode": { "repo": "bharathvbcr/WayLode", "tag": "v0.3.0", "schemas": { "devmap_store_schema": 45, "dc_store_schema": 1, "workbench_schema": 1 } },
                "devcouncil": { "repo": "bharathvbcr/DevCouncil", "rev": "16e0926224bb537b1d18ffaee1f6bcc63293dc6a", "schemas": { "devmap_store_schema": 45, "dc_store_schema": 1, "workbench_schema": 1 } },
                "manvi": { "repo": "bharathvbcr/Manvi", "rev": "5260fa88a6c67c52204b2b6436bb780f1164a9aa", "schemas": { "devmap_store_schema": 45, "dc_store_schema": 1, "workbench_schema": 1 } }
            },
            "targets": {
                "x86_64-unknown-linux-musl": {
                    "assets": [{
                        "name": "waylode-suite-0.3.0-x86_64-unknown-linux-musl.tar.gz",
                        "url": "https://github.com/bharathvbcr/WayLode/releases/download/v0.3.0/waylode-suite-0.3.0-x86_64-unknown-linux-musl.tar.gz",
                        "sha256": good_sha_x64,
                        "format": "tar.gz",
                        "binaries": ["wl", "wayloded"]
                    }]
                },
                "aarch64-unknown-linux-musl": {
                    "assets": [{
                        "name": "waylode-suite-0.3.0-aarch64-unknown-linux-musl.tar.gz",
                        "url": "https://github.com/bharathvbcr/WayLode/releases/download/v0.3.0/waylode-suite-0.3.0-aarch64-unknown-linux-musl.tar.gz",
                        "sha256": good_sha_arm,
                        "format": "tar.gz",
                        "binaries": ["wl", "wayloded"]
                    }]
                }
            }
        });
        let lock_bytes = serde_json::to_vec(&valid_lock).unwrap();
        let valid_bundle = serde_json::to_vec(&serde_json::json!({
            "mediaType": "application/vnd.dev.sigstore.bundle+json;version=0.3",
            "verificationMaterial": { "certificate": { "rawBytes": "AA==" } },
            "messageSignature": { "signature": "AQ==" }
        }))
        .unwrap();

        let expected_identity =
            "https://github.com/bharathvbcr/WayLode/.github/workflows/release.yml@refs/tags/v0.3.0";

        let resolved_x64 = resolve_verified_suite_lockfile_asset(
            &lock_bytes,
            &valid_bundle,
            "0.3.0",
            "x86_64",
            ReleaseChannel::OssStable,
            None,
            None,
            |bytes, _bundle, identity, issuer| {
                assert_eq!(bytes, lock_bytes.as_slice());
                assert_eq!(identity, expected_identity);
                assert_eq!(issuer, SIGSTORE_GITHUB_OIDC_ISSUER);
                Ok(())
            },
        )
        .expect("verified lockfile must resolve x86_64 musl asset");
        assert_eq!(resolved_x64.sha256, good_sha_x64);
        assert_eq!(
            resolved_x64.name,
            "waylode-suite-0.3.0-x86_64-unknown-linux-musl.tar.gz"
        );

        let resolved_arm = resolve_verified_suite_lockfile_asset(
            &lock_bytes,
            &valid_bundle,
            "0.3.0",
            "aarch64",
            ReleaseChannel::OssStable,
            None,
            None,
            |_, _, _, _| Ok(()),
        )
        .expect("verified lockfile must resolve aarch64 musl asset");
        assert_eq!(resolved_arm.sha256, good_sha_arm);

        // Sigstore verifier failure must fail closed.
        let sig_err = resolve_verified_suite_lockfile_asset(
            &lock_bytes,
            &valid_bundle,
            "0.3.0",
            "x86_64",
            ReleaseChannel::OssStable,
            None,
            None,
            |_, _, _, _| Err(UpdaterError::InvalidSignature("bad cert identity".into())),
        );
        assert!(matches!(sig_err, Err(UpdaterError::InvalidSignature(_))));

        // Malformed Sigstore bundle must fail closed before invoking verifier.
        let bad_bundle = b"{\"mediaType\":\"wrong\"}";
        let bundle_err = resolve_verified_suite_lockfile_asset(
            &lock_bytes,
            bad_bundle,
            "0.3.0",
            "x86_64",
            ReleaseChannel::OssStable,
            None,
            None,
            |_, _, _, _| panic!("verifier must not run on malformed bundle"),
        );
        assert!(matches!(bundle_err, Err(UpdaterError::InvalidSignature(_))));

        // Suite version mismatch against channel manifest version must fail closed.
        let ver_err = resolve_verified_suite_lockfile_asset(
            &lock_bytes,
            &valid_bundle,
            "0.3.1",
            "x86_64",
            ReleaseChannel::OssStable,
            None,
            None,
            |_, _, _, _| Ok(()),
        );
        assert!(matches!(ver_err, Err(UpdaterError::InvalidManifestJson(_))));

        // Tampered suite-lock.json against a bundle with messageDigest must fail closed before verifier runs.
        let digest_b64 =
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(&lock_bytes));
        let bundle_with_digest = serde_json::to_vec(&serde_json::json!({
            "mediaType": "application/vnd.dev.sigstore.bundle+json;version=0.3",
            "verificationMaterial": { "certificate": { "rawBytes": "AA==" } },
            "messageSignature": {
                "messageDigest": { "algorithm": "SHA2_256", "digest": digest_b64 },
                "signature": "AQ=="
            }
        }))
        .unwrap();
        let mut tampered_lock_bytes = lock_bytes.clone();
        tampered_lock_bytes.push(b' ');
        let tampered_err = resolve_verified_suite_lockfile_asset(
            &tampered_lock_bytes,
            &bundle_with_digest,
            "0.3.0",
            "x86_64",
            ReleaseChannel::OssStable,
            None,
            None,
            |_, _, _, _| panic!("verifier must not run on messageDigest mismatch"),
        );
        assert!(matches!(
            tampered_err,
            Err(UpdaterError::InvalidSignature(_))
        ));

        // Cross-repo schema mismatch in suite-lock.json must fail closed before any archive download.
        let mut bad_schema_lock = valid_lock.clone();
        bad_schema_lock["components"]["manvi"]["schemas"]["devmap_store_schema"] =
            serde_json::json!(999);
        let bad_schema_bytes = serde_json::to_vec(&bad_schema_lock).unwrap();
        let schema_err = resolve_verified_suite_lockfile_asset(
            &bad_schema_bytes,
            &valid_bundle,
            "0.3.0",
            "x86_64",
            ReleaseChannel::OssStable,
            None,
            None,
            |_, _, _, _| Ok(()),
        );
        assert!(matches!(
            schema_err,
            Err(UpdaterError::InvalidManifestJson(_))
        ));

        // Non-allowlisted HTTPS archive URL must fail closed.
        let mut evil_lock = valid_lock.clone();
        evil_lock["targets"]["x86_64-unknown-linux-musl"]["assets"][0]["url"] =
            serde_json::json!("https://evil.example.com/waylode-suite.tar.gz");
        let evil_bytes = serde_json::to_vec(&evil_lock).unwrap();
        let url_err = resolve_verified_suite_lockfile_asset(
            &evil_bytes,
            &valid_bundle,
            "0.3.0",
            "x86_64",
            ReleaseChannel::OssStable,
            None,
            None,
            |_, _, _, _| Ok(()),
        );
        assert!(matches!(url_err, Err(UpdaterError::InsecureUrl(_))));
    }

    #[cfg(unix)]
    #[test]
    fn verify_suite_lockfile_with_cosign_binary_invokes_expected_flags_and_fails_closed_when_missing(
    ) {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let args_log = dir.path().join("args.log");
        let stub = dir.path().join("cosign-stub");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\nexit 0\n",
            args_log.display()
        );
        std::fs::write(&stub, script).unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

        let identity = suite_lockfile_workflow_identity("v0.3.0");
        verify_suite_lockfile_with_cosign_binary(
            stub.to_str().unwrap(),
            b"{\"suite_version\":\"v0.3.0\"}",
            b"{\"mediaType\":\"application/vnd.dev.sigstore.bundle+json;version=0.3\",\"verificationMaterial\":{},\"messageSignature\":{}}",
            &identity,
            SIGSTORE_GITHUB_OIDC_ISSUER,
        )
        .expect("stub cosign returning 0 must succeed");

        let logged = std::fs::read_to_string(&args_log).unwrap();
        let lines: Vec<&str> = logged.lines().collect();
        assert_eq!(lines[0], "verify-blob");
        assert_eq!(lines[1], "--bundle");
        assert_eq!(lines[3], "--certificate-identity");
        assert_eq!(lines[4], identity);
        assert_eq!(lines[5], "--certificate-oidc-issuer");
        assert_eq!(lines[6], SIGSTORE_GITHUB_OIDC_ISSUER);
        assert_eq!(lines.len(), 8);

        // Failing cosign exit code must fail closed.
        let fail_stub = dir.path().join("cosign-fail");
        std::fs::write(
            &fail_stub,
            "#!/bin/sh\necho 'invalid signature' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&fail_stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let err = verify_suite_lockfile_with_cosign_binary(
            fail_stub.to_str().unwrap(),
            b"{}",
            b"{}",
            &identity,
            SIGSTORE_GITHUB_OIDC_ISSUER,
        )
        .unwrap_err();
        assert!(matches!(err, UpdaterError::InvalidSignature(_)));

        // Missing cosign binary must fail closed.
        let missing = dir.path().join("does-not-exist-cosign");
        let missing_err = verify_suite_lockfile_with_cosign_binary(
            missing.to_str().unwrap(),
            b"{}",
            b"{}",
            &identity,
            SIGSTORE_GITHUB_OIDC_ISSUER,
        )
        .unwrap_err();
        assert!(matches!(missing_err, UpdaterError::InvalidSignature(_)));
    }

    #[test]
    fn stage_and_extract_verified_suite_archive_enforces_sha256_before_extraction() {
        let dir = tempfile::tempdir().unwrap();
        let archive = build_test_tar_gz(&[
            ("waylode-suite-0.3.0/wl", b'0', b"#!/bin/sh\necho wl\n"),
            ("waylode-suite-0.3.0/wayloded", b'0', b"#!/bin/sh\necho d\n"),
        ]);
        let good_sha = sha256_hex(&archive);
        let bad_asset = SuiteLockAsset {
            name: "waylode-suite-0.3.0-x86_64-unknown-linux-musl.tar.gz".to_string(),
            url: "https://github.com/bharathvbcr/WayLode/releases/download/v0.3.0/waylode-suite-0.3.0-x86_64-unknown-linux-musl.tar.gz".to_string(),
            sha256: "0000000000000000000000000000000000000000000000000000000000000000".to_string(),
            format: "tar.gz".to_string(),
            binaries: vec!["wl".to_string(), "wayloded".to_string()],
        };

        let err =
            stage_and_extract_verified_suite_archive(dir.path(), &bad_asset, &archive).unwrap_err();
        assert!(matches!(err, UpdaterError::PayloadDigestMismatch { .. }));
        assert!(!dir.path().join("suite-lock-extracted").exists());

        let good_asset = SuiteLockAsset {
            sha256: good_sha,
            ..bad_asset
        };
        let extracted = stage_and_extract_verified_suite_archive(dir.path(), &good_asset, &archive)
            .expect("matching sha256 must extract archive");
        assert!(extracted.join("wl").is_file());
        assert!(extracted.join("wayloded").is_file());
    }

    #[test]
    fn detect_linux_install_method_handles_custom_bin_dir_and_co_located_companions() {
        let dir = tempfile::tempdir().unwrap();
        let custom_bin = dir.path().join("custom-prefix");
        std::fs::create_dir_all(&custom_bin).unwrap();
        let exe = custom_bin.join("wl");
        std::fs::write(&exe, b"bin").unwrap();

        // Matching absolute WAYLODE_BIN_DIR classifies as linux_headless_suite.
        assert_eq!(
            detect_linux_install_method_with_bin_dir(
                None,
                false,
                false,
                false,
                Some(&exe),
                None,
                Some(&custom_bin),
            ),
            "linux_headless_suite"
        );

        // Relative WAYLODE_BIN_DIR must be ignored.
        assert_eq!(
            detect_linux_install_method_with_bin_dir(
                None,
                false,
                false,
                false,
                Some(&exe),
                None,
                Some(Path::new("relative/bin")),
            ),
            "unknown"
        );

        // Co-located suite companion binaries classify custom prefix as linux_headless_suite.
        std::fs::write(custom_bin.join("wayloded"), b"bin").unwrap();
        assert_eq!(
            detect_linux_install_method_with_bin_dir(
                None,
                false,
                false,
                false,
                Some(&exe),
                None,
                None,
            ),
            "linux_headless_suite"
        );

        // Cargo build directory (has .fingerprint and deps) must NOT be misclassified.
        let cargo_target = dir.path().join("target/debug");
        std::fs::create_dir_all(cargo_target.join(".fingerprint")).unwrap();
        std::fs::create_dir_all(cargo_target.join("deps")).unwrap();
        let cargo_exe = cargo_target.join("wl");
        std::fs::write(&cargo_exe, b"bin").unwrap();
        std::fs::write(cargo_target.join("wayloded"), b"bin").unwrap();
        assert_eq!(
            detect_linux_install_method_with_bin_dir(
                None,
                false,
                false,
                false,
                Some(&cargo_exe),
                None,
                None,
            ),
            "unknown"
        );
    }

    #[test]
    fn tampered_or_mismatched_notes_url_is_rejected_by_evaluator_and_preflight() {
        let (sk, pub_b64) = test_minisign_keypair([0x51; 32], *b"NOTES001");
        let keyring = UpdaterKeyring::new(&pub_b64, None).expect("valid keyring");
        let valid_json = test_signed_channel_manifest_json(
            &sk,
            *b"NOTES001",
            "0.4.0",
            "oss-stable",
            &["oss-stable"],
            REPOSITORY_URL,
            false,
            100,
        );
        let entitlement = LabsEntitlementState::NotEntitled {
            reason: "oss".to_string(),
        };

        // Case A: Attacker replaces manifest.waylode.notes_url with an arbitrary HTTPS URL
        // while keeping the valid waylode.meta_sig intact.
        let mut attacker_manifest: ChannelManifest = serde_json::from_str(&valid_json).unwrap();
        attacker_manifest.waylode.notes_url = "https://evil.example/phish".to_string();
        let attacker_json = serde_json::to_string(&attacker_manifest).unwrap();

        let eval_err = evaluate_channel_manifest_with_keyring_and_broker(
            &attacker_json,
            "0.2.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            &keyring,
            "install-1",
            ChannelCheckMode::Manual,
            &PolicyLoadOutcome::Absent,
            &entitlement,
            DowngradePolicy::Disallow,
            None,
        )
        .unwrap_err();
        assert!(
            matches!(
                eval_err,
                UpdaterError::InsecureUrl(_) | UpdaterError::InvalidManifestJson(_)
            ),
            "expected attacker notes_url to fail closed, got {eval_err:?}"
        );

        let preflight_err = preflight_verify_channel_manifest_with_options(
            &attacker_manifest,
            "0.2.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            "install-1",
            true,
            &keyring,
            &PolicyLoadOutcome::Absent,
            &entitlement,
            DowngradePolicy::Disallow,
        )
        .unwrap_err();
        assert!(
            matches!(
                preflight_err,
                UpdaterError::InsecureUrl(_) | UpdaterError::InvalidManifestJson(_)
            ),
            "expected preflight to reject attacker notes_url, got {preflight_err:?}"
        );

        // Case B: manifest.waylode.notes_url uses an allowlisted host, but disagrees with signed meta.notes_url.
        let mut mismatched_manifest: ChannelManifest = serde_json::from_str(&valid_json).unwrap();
        mismatched_manifest.waylode.notes_url =
            "https://github.com/bharathvbcr/waylode-releases/releases/tag/v0.4.0".to_string();
        let mismatched_json = serde_json::to_string(&mismatched_manifest).unwrap();

        let mismatch_eval = evaluate_channel_manifest_with_keyring_and_broker(
            &mismatched_json,
            "0.2.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            &keyring,
            "install-1",
            ChannelCheckMode::Manual,
            &PolicyLoadOutcome::Absent,
            &entitlement,
            DowngradePolicy::Disallow,
            None,
        )
        .unwrap_err();
        assert!(
            matches!(&mismatch_eval, UpdaterError::InvalidSignature(why) if why.contains("notes_url")),
            "expected mismatched notes_url to return InvalidSignature, got {mismatch_eval:?}"
        );

        let mismatch_preflight = preflight_verify_channel_manifest_with_options(
            &mismatched_manifest,
            "0.2.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            "install-1",
            true,
            &keyring,
            &PolicyLoadOutcome::Absent,
            &entitlement,
            DowngradePolicy::Disallow,
        )
        .unwrap_err();
        assert!(
            matches!(&mismatch_preflight, UpdaterError::InvalidSignature(why) if why.contains("notes_url")),
            "expected preflight mismatched notes_url to return InvalidSignature, got {mismatch_preflight:?}"
        );
    }

    #[test]
    fn legacy_schema_1_manifest_without_signed_notes_url_uses_deterministic_url() {
        let (sk, pub_b64) = test_minisign_keypair([0x52; 32], *b"LEGAC001");
        let keyring = UpdaterKeyring::new(&pub_b64, None).expect("valid keyring");
        let entitlement = LabsEntitlementState::NotEntitled {
            reason: "oss".to_string(),
        };

        let make_legacy_manifest = |base_url: &str, waylode_notes_url: &str| -> ChannelManifest {
            let version = "0.4.0";
            let notes = format!("Waylode {version} release notes");
            let installer_name = format!("Waylode_{version}_amd64.AppImage");
            let installer_bytes = format!("signed-installer-payload-{version}");
            let installer_sha = sha256_hex(installer_bytes.as_bytes());
            let installer_sig = test_minisign_sign(
                &sk,
                *b"LEGAC001",
                installer_bytes.as_bytes(),
                &installer_name,
                version,
            );
            let mut meta_platforms = BTreeMap::new();
            meta_platforms.insert(
                "linux-x86_64-appimage".to_string(),
                SignedPlatformHash {
                    file: installer_name.clone(),
                    sha256: installer_sha,
                },
            );
            let meta = SignedUpdateMeta {
                schema: 1,
                version: version.to_string(),
                channels: vec!["oss-stable".to_string()],
                min_supported: None,
                critical: false,
                notes_sha256: sha256_hex(notes.as_bytes()),
                notes_url: None,
                platforms: meta_platforms,
            };
            let meta_text = serde_json::to_string_pretty(&meta).unwrap();
            let meta_name = format!("Waylode_{version}_update-meta.json");
            let meta_sig =
                test_minisign_sign(&sk, *b"LEGAC001", meta_text.as_bytes(), &meta_name, version);
            let mut platforms = BTreeMap::new();
            platforms.insert(
                "linux-x86_64-appimage".to_string(),
                PlatformTarget {
                    url: format!("{base_url}/releases/download/v{version}/{installer_name}"),
                    signature: installer_sig,
                },
            );
            ChannelManifest {
                version: version.to_string(),
                notes,
                pub_date: "2026-12-19T00:00:00Z".to_string(),
                platforms,
                waylode: WaylodeManifestBlock {
                    schema: 1,
                    channel: "oss-stable".to_string(),
                    halted: false,
                    halt_reason: String::new(),
                    rollout: RolloutConfig { percent: 100 },
                    notes_url: waylode_notes_url.to_string(),
                    meta: base64::engine::general_purpose::STANDARD.encode(meta_text.as_bytes()),
                    meta_sig,
                },
            }
        };

        // Allowlisted public legacy manifest succeeds with deterministic tag URL.
        let legacy_public = make_legacy_manifest(
            REPOSITORY_URL,
            &format!("{REPOSITORY_URL}/releases/tag/v0.4.0"),
        );
        let decision = evaluate_channel_manifest_with_keyring_and_broker(
            &serde_json::to_string(&legacy_public).unwrap(),
            "0.2.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            &keyring,
            "install-1",
            ChannelCheckMode::Manual,
            &PolicyLoadOutcome::Absent,
            &entitlement,
            DowngradePolicy::Disallow,
            None,
        )
        .expect("legacy schema:1 manifest with allowlisted notes_url must succeed");
        assert_eq!(
            decision.notes_url,
            "https://github.com/bharathvbcr/WayLode/releases/tag/v0.4.0"
        );

        // Legacy manifest with attacker notes_url is still rejected.
        let legacy_evil = make_legacy_manifest(REPOSITORY_URL, "https://evil.example/phish");
        let err = evaluate_channel_manifest_with_keyring_and_broker(
            &serde_json::to_string(&legacy_evil).unwrap(),
            "0.2.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            &keyring,
            "install-1",
            ChannelCheckMode::Manual,
            &PolicyLoadOutcome::Absent,
            &entitlement,
            DowngradePolicy::Disallow,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, UpdaterError::InsecureUrl(_)));

        // Enterprise custom_update_base_url uses strict enterprise origin (no fallback to GitHub).
        let corp_base = "https://updates.corp.example/waylode";
        let mut policy = crate::enterprise_policy::EnterprisePolicy::default();
        policy.custom_update_base_url = Some(corp_base.to_string());
        let outcome = PolicyLoadOutcome::Loaded {
            policy,
            path: PathBuf::from("/etc/waylode/policy.json"),
        };

        let legacy_corp = make_legacy_manifest(
            corp_base,
            "https://updates.corp.example/waylode/releases/tag/v0.4.0",
        );
        let corp_decision = evaluate_channel_manifest_with_keyring_and_broker(
            &serde_json::to_string(&legacy_corp).unwrap(),
            "0.2.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            &keyring,
            "install-1",
            ChannelCheckMode::Manual,
            &outcome,
            &entitlement,
            DowngradePolicy::Disallow,
            None,
        )
        .expect("enterprise custom_update_base_url legacy manifest must succeed");
        assert_eq!(
            corp_decision.notes_url,
            "https://updates.corp.example/waylode/releases/tag/v0.4.0"
        );

        let corp_github_fallback = make_legacy_manifest(
            corp_base,
            "https://github.com/bharathvbcr/WayLode/releases/tag/v0.4.0",
        );
        let err = evaluate_channel_manifest_with_keyring_and_broker(
            &serde_json::to_string(&corp_github_fallback).unwrap(),
            "0.2.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            &keyring,
            "install-1",
            ChannelCheckMode::Manual,
            &outcome,
            &entitlement,
            DowngradePolicy::Disallow,
            None,
        )
        .unwrap_err();
        assert!(matches!(
            err,
            UpdaterError::CustomUpdateUrlMismatch { .. } | UpdaterError::InsecureUrl(_)
        ));
    }

    #[test]
    fn linux_headless_suite_apply_rejects_tampered_binary_and_missing_digest_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let staging_dir = dir.path().join("staging");
        let install_target = dir.path().join("bin");
        std::fs::create_dir_all(&staging_dir).unwrap();
        std::fs::create_dir_all(&install_target).unwrap();

        std::fs::write(install_target.join("wl"), b"#!/bin/sh\necho old-wl\n").unwrap();
        std::fs::write(install_target.join("wayloded"), b"#!/bin/sh\necho old-d\n").unwrap();

        let archive = build_test_tar_gz(&[
            ("waylode-suite-0.4.0/wl", b'0', b"#!/bin/sh\necho new-wl\n"),
            (
                "waylode-suite-0.4.0/wayloded",
                b'0',
                b"#!/bin/sh\necho new-d\n",
            ),
        ]);
        let archive_sha = sha256_hex(&archive);
        let asset = SuiteLockAsset {
            name: "waylode-suite-0.4.0-x86_64-unknown-linux-musl.tar.gz".to_string(),
            url: "https://github.com/bharathvbcr/WayLode/releases/download/v0.4.0/waylode-suite-0.4.0-x86_64-unknown-linux-musl.tar.gz".to_string(),
            sha256: archive_sha.clone(),
            format: "tar.gz".to_string(),
            binaries: vec!["wl".to_string(), "wayloded".to_string()],
        };
        let extracted = stage_and_extract_verified_suite_archive(&staging_dir, &asset, &archive)
            .expect("valid archive must stage and extract");
        let (sk, pub_b64) = test_minisign_keypair([0x53; 32], *b"SUITE001");
        let keyring = UpdaterKeyring::new(&pub_b64, None).expect("valid keyring");
        let archive_sig = test_minisign_sign(&sk, *b"SUITE001", &archive, &asset.name, "0.4.0");
        let staged = StagedUpdate {
            version: "0.4.0".to_string(),
            channel: ReleaseChannel::OssStable,
            platform: "linux-x86_64-musl".to_string(),
            file_name: asset.name.clone(),
            sha256: archive_sha,
            signature: archive_sig,
            staged_path: extracted.clone(),
            size_bytes: archive.len() as u64,
            staged_at_unix: 1,
            is_downgrade: false,
        };

        // Case A: Modify a staged binary after extraction; apply must fail closed without touching install_target.
        std::fs::write(extracted.join("wl"), b"#!/bin/sh\necho pwned\n").unwrap();
        let err = apply_staged_update_with_health_check(
            &staging_dir,
            &staged,
            InstallKind::LinuxHeadlessSuite,
            &install_target,
            "0.3.0",
            &keyring,
            &BusyWorkloadSnapshot::default(),
            &PolicyLoadOutcome::Absent,
            |_| Ok(()),
        )
        .unwrap_err();
        assert!(
            matches!(err, UpdaterError::PayloadDigestMismatch { .. }),
            "expected PayloadDigestMismatch on tampered staged suite binary, got {err:?}"
        );
        assert_eq!(
            std::fs::read(install_target.join("wl")).unwrap(),
            b"#!/bin/sh\necho old-wl\n"
        );

        // Restore valid binary, then remove the digest manifest; apply must still fail closed.
        std::fs::write(extracted.join("wl"), b"#!/bin/sh\necho new-wl\n").unwrap();
        let manifest_path = staging_dir.join(SUITE_STAGED_MANIFEST_FILE);
        let saved_manifest = std::fs::read(&manifest_path).unwrap();
        std::fs::remove_file(&manifest_path).unwrap();
        let err = apply_staged_update_with_health_check(
            &staging_dir,
            &staged,
            InstallKind::LinuxHeadlessSuite,
            &install_target,
            "0.3.0",
            &keyring,
            &BusyWorkloadSnapshot::default(),
            &PolicyLoadOutcome::Absent,
            |_| Ok(()),
        )
        .unwrap_err();
        assert!(
            matches!(&err, UpdaterError::StagingIo(why) if why.contains(SUITE_STAGED_MANIFEST_FILE)),
            "expected failure when staged suite manifest is missing, got {err:?}"
        );
        assert_eq!(
            std::fs::read(install_target.join("wl")).unwrap(),
            b"#!/bin/sh\necho old-wl\n"
        );

        // Restore digest manifest; unmodified suite must now swap cleanly.
        std::fs::write(&manifest_path, saved_manifest).unwrap();
        let outcome = apply_staged_update_with_health_check(
            &staging_dir,
            &staged,
            InstallKind::LinuxHeadlessSuite,
            &install_target,
            "0.3.0",
            &keyring,
            &BusyWorkloadSnapshot::default(),
            &PolicyLoadOutcome::Absent,
            |_| Ok(()),
        )
        .expect("verified unmodified staged suite must swap cleanly");
        assert!(outcome.applied);
        assert_eq!(
            std::fs::read(install_target.join("wl")).unwrap(),
            b"#!/bin/sh\necho new-wl\n"
        );
    }

    /// What another process staged is only as good as the signed lock beside it.
    #[test]
    fn an_unsigned_staged_suite_needs_the_signed_lock_that_pins_it() {
        let Ok(musl_target) = headless_suite_musl_target(std::env::consts::ARCH) else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let schemas = serde_json::json!({
            "devmap_store_schema": 45, "dc_store_schema": 1, "workbench_schema": 1
        });
        let name = format!("waylode-suite-0.3.0-{musl_target}.tar.gz");
        let pinned = "a1b2c3d4e5f60718293a4b5c6d7e8f90123456789abcdef0123456789abcdef0";
        let lockfile_bytes = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "suite_version": "v0.3.0",
            "repo": "bharathvbcr/WayLode",
            "schemas": schemas,
            "components": {
                "waylode": { "repo": "bharathvbcr/WayLode", "tag": "v0.3.0", "schemas": schemas },
                "devcouncil": { "repo": "bharathvbcr/DevCouncil", "rev": "16e0926224bb537b1d18ffaee1f6bcc63293dc6a", "schemas": schemas },
                "manvi": { "repo": "bharathvbcr/Manvi", "rev": "5260fa88a6c67c52204b2b6436bb780f1164a9aa", "schemas": schemas }
            },
            "targets": { musl_target: { "assets": [{
                "name": name,
                "url": format!("https://github.com/bharathvbcr/WayLode/releases/download/v0.3.0/{name}"),
                "sha256": pinned,
                "format": "tar.gz",
                "binaries": ["wl", "wayloded"]
            }] } }
        }))
        .unwrap();
        let bundle_bytes = serde_json::to_vec(&serde_json::json!({
            "mediaType": "application/vnd.dev.sigstore.bundle+json;version=0.3",
            "verificationMaterial": { "certificate": { "rawBytes": "AA==" } },
            "messageSignature": { "signature": "AQ==" }
        }))
        .unwrap();
        let staged = |version: &str, sha256: &str, signature: &str| StagedUpdate {
            version: version.to_string(),
            channel: ReleaseChannel::OssStable,
            platform: "linux-x86_64-musl".to_string(),
            file_name: name.clone(),
            sha256: sha256.to_string(),
            signature: signature.to_string(),
            staged_path: dir.path().join("suite-lock-extracted"),
            size_bytes: 0,
            staged_at_unix: 0,
            is_downgrade: false,
        };
        let check = |staged: &StagedUpdate, verdict: Result<(), UpdaterError>| {
            authenticate_staged_suite_with_verifier(dir.path(), staged, None, |_, _, _, _| verdict)
        };

        // No lock, then the lock: only then the archive it pins is authentic.
        let good = staged("0.3.0", pinned, "");
        assert!(matches!(
            check(&good, Ok(())),
            Err(UpdaterError::InvalidSignature(_))
        ));
        persist_staged_suite_lock(
            dir.path(),
            &VerifiedSuiteLock {
                asset: SuiteLockAsset {
                    name: name.clone(),
                    url: String::new(),
                    sha256: pinned.to_string(),
                    format: "tar.gz".to_string(),
                    binaries: Vec::new(),
                },
                lockfile_bytes,
                bundle_bytes,
            },
        )
        .unwrap();
        check(&good, Ok(())).expect("the pinned archive is authentic");

        // Not with a bundle Sigstore rejects, another archive, or another version.
        let rejected = Err(UpdaterError::InvalidSignature("bad identity".to_string()));
        assert!(matches!(
            check(&good, rejected),
            Err(UpdaterError::InvalidSignature(_))
        ));
        assert!(matches!(
            check(&staged("0.3.0", &"0".repeat(64), ""), Ok(())),
            Err(UpdaterError::PayloadDigestMismatch { .. })
        ));
        assert!(check(&staged("0.4.0", pinned, ""), Ok(())).is_err());

        // A signature is checked against the keyring on apply, not here.
        let unasked = Err(UpdaterError::InvalidSignature("unasked".to_string()));
        check(&staged("0.3.0", pinned, "sig"), unasked).unwrap();
    }

    /// The broker refuses a pinned client whose digest is not the pinned one, so
    /// the pins must follow the binaries: forward, and back again.
    #[test]
    fn a_suite_swap_moves_the_broker_pins_with_the_binaries() {
        for (layout, manifest) in [
            ("prefix/bin", "prefix/share/waylode/cred-broker-pins.sha256"),
            ("tools", "tools/cred-broker-pins.sha256"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let staging_dir = dir.path().join("staging");
            let bin_dir = dir.path().join(layout);
            let manifest = dir.path().join(manifest);
            std::fs::create_dir_all(&bin_dir).unwrap();
            std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
            std::fs::write(bin_dir.join("wayloded"), b"old-d").unwrap();
            std::fs::write(bin_dir.join("manvi"), b"old-manvi").unwrap();

            let canonical = std::fs::canonicalize(&bin_dir).unwrap();
            let pins = |wayloded: &[u8]| {
                format!(
                    "# pins\n{}  {}\n{}  {}\n",
                    sha256_hex(wayloded),
                    canonical.join("wayloded").display(),
                    "0".repeat(64),
                    canonical.join("manvi").display()
                )
            };
            std::fs::write(&manifest, pins(b"old-d")).unwrap();

            let file_name = "waylode-suite-9.0.0.tar.gz";
            let archive = build_test_tar_gz(&[("wayloded", b'0', b"new-d")]);
            let (sk, pub_b64) = test_minisign_keypair([0x55; 32], *b"PINS0001");
            let keyring = UpdaterKeyring::new(&pub_b64, None).expect("valid keyring");
            std::fs::create_dir_all(&staging_dir).unwrap();
            let staged_path = staging_dir.join(file_name);
            std::fs::write(&staged_path, &archive).unwrap();
            let staged = StagedUpdate {
                version: "9.0.0".to_string(),
                channel: ReleaseChannel::OssStable,
                platform: "linux-x86_64-musl".to_string(),
                file_name: file_name.to_string(),
                sha256: sha256_hex(&archive),
                signature: test_minisign_sign(&sk, *b"PINS0001", &archive, file_name, "9.0.0"),
                staged_path,
                size_bytes: archive.len() as u64,
                staged_at_unix: 1,
                is_downgrade: false,
            };
            let read = || std::fs::read_to_string(&manifest).unwrap();
            let apply = |health: Result<(), String>| {
                apply_staged_update_with_health_check(
                    &staging_dir,
                    &staged,
                    InstallKind::LinuxHeadlessSuite,
                    &bin_dir,
                    "0.3.0",
                    &keyring,
                    &BusyWorkloadSnapshot::default(),
                    &PolicyLoadOutcome::Absent,
                    |_| {
                        assert_eq!(read(), pins(b"new-d"), "{layout}");
                        health
                    },
                )
            };

            assert!(apply(Err("does not start".to_string())).is_err());
            assert_eq!(read(), pins(b"old-d"), "{layout}");

            let outcome = apply(Ok(())).expect("healthy suite swaps");
            assert!(outcome.broker_pins_updated);
            assert_eq!(read(), pins(b"new-d"), "{layout}");

            rollback_last_swap(&staging_dir).expect("rolls back");
            assert_eq!(std::fs::read(bin_dir.join("wayloded")).unwrap(), b"old-d");
            assert_eq!(read(), pins(b"old-d"), "{layout}");
            assert!(!bin_dir.join(SUITE_BACKUP_DIR).exists());
        }
    }

    #[test]
    fn apply_staged_update_refuses_unauthorized_downgrade() {
        let dir = tempfile::tempdir().unwrap();
        let staging_dir = dir.path().join("staging");
        let install_target = dir.path().join("bin");
        std::fs::create_dir_all(&staging_dir).unwrap();
        std::fs::create_dir_all(&install_target).unwrap();
        std::fs::write(install_target.join("wl"), b"current-0.3.0-binary").unwrap();

        // A signed suite with nothing wrong but its version.
        let archive = build_test_tar_gz(&[("waylode-suite-0.2.0/wl", b'0', b"older-0.2.0-binary")]);
        let payload = archive.as_slice();
        let file_name = "waylode-suite-0.2.0-x86_64-unknown-linux-musl.tar.gz";
        let staged_path = staging_dir.join(file_name);
        std::fs::write(&staged_path, payload).unwrap();

        let (sk, pub_b64) = test_minisign_keypair([0x54; 32], *b"DWNAPL01");
        let keyring = UpdaterKeyring::new(&pub_b64, None).expect("valid keyring");
        let sig = test_minisign_sign(&sk, *b"DWNAPL01", payload, file_name, "0.2.0");

        let staged = StagedUpdate {
            version: "0.2.0".to_string(),
            channel: ReleaseChannel::OssStable,
            platform: "linux-x86_64-musl".to_string(),
            file_name: file_name.to_string(),
            sha256: sha256_hex(payload),
            signature: sig,
            staged_path,
            size_bytes: payload.len() as u64,
            staged_at_unix: 1,
            is_downgrade: false,
        };
        let apply = |kind: InstallKind| {
            apply_staged_update_with_health_check(
                &staging_dir,
                &staged,
                kind,
                &install_target,
                "0.3.0",
                &keyring,
                &BusyWorkloadSnapshot::default(),
                &PolicyLoadOutcome::Absent,
                |_| Ok(()),
            )
            .unwrap_err()
        };

        let err = apply(InstallKind::LinuxHeadlessSuite);
        assert!(
            matches!(err, UpdaterError::DowngradeRefused { .. }),
            "expected DowngradeRefused at apply time, got {err:?}"
        );
        // An install that is not updated in place is refused as that, whatever
        // the version: no other version would be applied there either.
        let err = apply(InstallKind::LinuxAppImage);
        assert!(
            matches!(err, UpdaterError::UnsupportedInstallMethod(_)),
            "expected UnsupportedInstallMethod for an AppImage, got {err:?}"
        );
        assert_eq!(
            std::fs::read(install_target.join("wl")).unwrap(),
            b"current-0.3.0-binary"
        );
    }

    #[test]
    fn preflight_verify_accepts_next_pubkey_and_rejects_bad_urls_and_garbage_platform_sig() {
        let (_primary_sk, primary_pub) = test_minisign_keypair([0x55; 32], *b"PRIMKY01");
        let (next_sk, next_pub) = test_minisign_keypair([0x56; 32], *b"NEXTKY01");
        let keyring = UpdaterKeyring::new(&primary_pub, Some(next_pub)).expect("valid keyring");
        let entitlement = LabsEntitlementState::NotEntitled {
            reason: "oss".to_string(),
        };

        let manifest_json = test_signed_channel_manifest_json(
            &next_sk,
            *b"NEXTKY01",
            "0.4.0",
            "oss-stable",
            &["oss-stable"],
            REPOSITORY_URL,
            false,
            100,
        );
        let manifest: ChannelManifest = serde_json::from_str(&manifest_json).unwrap();

        // Manifest signed with nextPubkey must succeed.
        let decision = preflight_verify_channel_manifest_with_options(
            &manifest,
            "0.2.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            "install-1",
            true,
            &keyring,
            &PolicyLoadOutcome::Absent,
            &entitlement,
            DowngradePolicy::Disallow,
        )
        .expect("preflight must accept manifest signed with nextPubkey");
        assert!(
            matches!(decision, PreflightDecision::Eligible(ref target) if target.version == "0.4.0"),
            "expected Eligible(0.4.0), got {decision:?}"
        );

        // Non-allowlisted platform URL must be rejected.
        let mut bad_url_manifest = manifest.clone();
        bad_url_manifest
            .platforms
            .get_mut("linux-x86_64-appimage")
            .unwrap()
            .url = "https://evil.example/Waylode_0.4.0_amd64.AppImage".to_string();
        let err = preflight_verify_channel_manifest_with_options(
            &bad_url_manifest,
            "0.2.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            "install-1",
            true,
            &keyring,
            &PolicyLoadOutcome::Absent,
            &entitlement,
            DowngradePolicy::Disallow,
        )
        .unwrap_err();
        assert!(matches!(err, UpdaterError::InsecureUrl(_)));

        // Non-empty garbage platform signature must be rejected.
        let mut bad_sig_manifest = manifest;
        bad_sig_manifest
            .platforms
            .get_mut("linux-x86_64-appimage")
            .unwrap()
            .signature = "not-a-valid-minisign-box".to_string();
        let err = preflight_verify_channel_manifest_with_options(
            &bad_sig_manifest,
            "0.2.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            "install-1",
            true,
            &keyring,
            &PolicyLoadOutcome::Absent,
            &entitlement,
            DowngradePolicy::Disallow,
        )
        .unwrap_err();
        assert!(matches!(err, UpdaterError::InvalidSignature(_)));
    }

    #[test]
    fn channel_status_reports_rollback_availability_only_for_verified_existing_backup() {
        let dir = tempfile::tempdir().unwrap();
        let channel_path = dir.path().join("channel.json");
        let staging_dir = dir.path().join("staging");
        std::fs::create_dir_all(&staging_dir).unwrap();
        let policy = PolicyLoadOutcome::Absent;

        // Missing swap-state.json -> rollback_available: false, rollback_version: None.
        let status =
            channel_status_in(&channel_path, Some(staging_dir.as_path()), &policy).unwrap();
        assert!(!status.rollback_available);
        assert_eq!(status.rollback_version, None);

        // Malformed swap-state.json -> fail closed (false, None).
        std::fs::write(staging_dir.join(SWAP_JOURNAL_FILE), b"{not valid json").unwrap();
        let status =
            channel_status_in(&channel_path, Some(staging_dir.as_path()), &policy).unwrap();
        assert!(!status.rollback_available);
        assert_eq!(status.rollback_version, None);

        let backup_path = dir.path().join("backup-0.1.9");
        let make_journal = |state: &str| SwapJournal {
            schema_version: 1,
            version: "0.2.0".to_string(),
            previous_version: "0.1.9".to_string(),
            channel: ReleaseChannel::OssStable,
            install_kind: InstallKind::LinuxHeadlessSuite,
            install_target: dir.path().join("bin"),
            backup_path: backup_path.clone(),
            staged_path: staging_dir.join("staged.tar.gz"),
            state: state.to_string(),
            gatekeeper_preserved: false,
            windows_metadata: None,
            suite_binaries: Vec::new(),
            updated_at_unix: 1_700_000_000,
        };

        // Verified journal without backup on disk -> false, None.
        write_swap_journal(&staging_dir, &make_journal("verified")).unwrap();
        let status =
            channel_status_in(&channel_path, Some(staging_dir.as_path()), &policy).unwrap();
        assert!(!status.rollback_available);
        assert_eq!(status.rollback_version, None);

        // Verified journal with existing backup on disk -> true, Some("0.1.9").
        std::fs::create_dir_all(&backup_path).unwrap();
        let status =
            channel_status_in(&channel_path, Some(staging_dir.as_path()), &policy).unwrap();
        assert!(status.rollback_available);
        assert_eq!(status.rollback_version.as_deref(), Some("0.1.9"));

        // Already rolled_back journal (even if backup path still exists) -> false, None.
        write_swap_journal(&staging_dir, &make_journal("rolled_back")).unwrap();
        let status =
            channel_status_in(&channel_path, Some(staging_dir.as_path()), &policy).unwrap();
        assert!(!status.rollback_available);
        assert_eq!(status.rollback_version, None);
    }

    #[test]
    fn updater_channel_status_deserializes_legacy_json_without_rollback_fields() {
        let legacy_json = r#"{
            "current_version": "0.2.0-beta.2",
            "channel": "oss-stable",
            "track": "oss",
            "config_path": "/tmp/channel.json",
            "ptyd_preserves_terminals": true,
            "install_kind": "linux_headless_suite",
            "self_swap_supported": true
        }"#;
        let parsed: UpdaterChannelStatus =
            serde_json::from_str(legacy_json).expect("legacy fixture must deserialize");
        assert!(!parsed.rollback_available);
        assert_eq!(parsed.rollback_version, None);
    }
}
