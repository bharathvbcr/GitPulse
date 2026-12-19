//! Cryptographic verification for Waylode signed update manifests and
//! `tauri.conf.json` updater trust roots.
//!
//! Aligns with `scripts/sign-updater-assets.mjs` and
//! `scripts/publish-channel-manifests.mjs`:
//! - Parses minisign Ed25519 public keys from `plugins.updater.pubkey` and
//!   rejects missing, malformed, or known synthetic key IDs (`5741594C4F444531`
//!   / `WAYLODE1`).
//! - Verifies minisign `.sig` boxes (`Ed` pure Ed25519 and `ED` BLAKE2b-512
//!   prehashed Ed25519), including key ID, `file:<name>` and `version:<version>`
//!   trusted comment fields, payload signature, and global signature.
//! - Enforces HTTPS-only URLs, 64-char SHA-256 digests, channel eligibility,
//!   and strict SemVer non-downgrade protection.

use base64::Engine;
use blake2::{Blake2b512, Digest};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use url::Url;

/// Known synthetic/placeholder minisign key IDs that must never be shipped.
/// `5741594C4F444531` is ASCII `"WAYLODE1"`.
pub const SYNTHETIC_KEY_IDS: &[[u8; 8]] = &[*b"WAYLODE1", [0u8; 8]];

/// Parsed minisign Ed25519 public key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MinisignPublicKey {
    pub key_id: [u8; 8],
    pub verifying_key: [u8; 32],
}

/// Release channel for Waylode updates (`stable` or `beta` / `preview`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReleaseChannel {
    #[default]
    Stable,
    Beta,
}

impl ReleaseChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, UpdaterError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stable" => Ok(Self::Stable),
            "beta" | "preview" => Ok(Self::Beta),
            other => Err(UpdaterError::InvalidChannel(other.to_string())),
        }
    }

    pub fn accepts(self, manifest_channel: Self) -> bool {
        match self {
            Self::Stable => matches!(manifest_channel, Self::Stable),
            Self::Beta => true,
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

/// Signed flat update manifest (canonical payload format).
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

/// Platform entry inside `Waylode_<v>_update-meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateMetaPlatform {
    pub file: String,
    pub sha256: String,
}

/// Signed update metadata produced by `scripts/sign-updater-assets.mjs`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateMeta {
    pub schema: u32,
    pub version: String,
    pub channels: Vec<String>,
    #[serde(default)]
    pub min_supported: Option<String>,
    #[serde(default)]
    pub critical: bool,
    pub notes_sha256: String,
    pub platforms: BTreeMap<String, UpdateMetaPlatform>,
}

/// Platform entry inside a rolling channel manifest (`stable.json` / `beta.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelPlatformEntry {
    pub signature: String,
    pub url: String,
}

/// Rollout block inside `waylode` extension of a channel manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaylodeRollout {
    pub percent: u8,
}

/// `waylode` extension block emitted by `scripts/publish-channel-manifests.mjs`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaylodeManifestBlock {
    pub schema: u32,
    pub channel: String,
    pub halted: bool,
    #[serde(default)]
    pub halt_reason: String,
    pub rollout: WaylodeRollout,
    pub notes_url: String,
    /// Base64-encoded `Waylode_<v>_update-meta.json`.
    pub meta: String,
    /// Base64-encoded minisign `.sig` over `Waylode_<v>_update-meta.json`.
    pub meta_sig: String,
}

/// Rolling channel manifest (`stable.json` / `beta.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelManifest {
    pub version: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub pub_date: Option<String>,
    pub platforms: BTreeMap<String, ChannelPlatformEntry>,
    pub waylode: WaylodeManifestBlock,
}

/// Verified update returned after cryptographic and SemVer checks succeed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ValidatedUpdate {
    pub version: String,
    pub channel: ReleaseChannel,
    pub sha256: String,
    pub url: String,
    pub notes_url: Option<String>,
    pub signature_verified: bool,
}

/// Errors produced by key validation or update manifest verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdaterError {
    InvalidChannel(String),
    InvalidPublicKey(String),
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
    InvalidSha256(String),
    InsecureUrl(String),
    InvalidSignature(String),
    ReleaseHalted(String),
}

impl fmt::Display for UpdaterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidChannel(raw) => {
                write!(f, "invalid release channel '{raw}' (expected stable or beta)")
            }
            Self::InvalidPublicKey(msg) => write!(f, "invalid updater public key: {msg}"),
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
            Self::InvalidSha256(hex) => {
                write!(f, "invalid SHA-256 digest '{hex}' (expected 64 hex chars)")
            }
            Self::InsecureUrl(msg) => write!(f, "update URL rejected: {msg}"),
            Self::InvalidSignature(msg) => {
                write!(f, "update signature verification failed: {msg}")
            }
            Self::ReleaseHalted(reason) => write!(f, "release channel is halted: {reason}"),
        }
    }
}

impl std::error::Error for UpdaterError {}

/// Parsed SemVer 2.0.0 core + optional prerelease identifiers for strict ordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<String>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Result<Self, UpdaterError> {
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

/// Parses a base64-encoded minisign Ed25519 public key (the format stored in
/// `tauri.conf.json` `plugins.updater.pubkey`), rejecting malformed keys and
/// known synthetic placeholder key IDs (`5741594C4F444531` / `WAYLODE1`).
pub fn parse_minisign_pubkey(pubkey_b64: &str) -> Result<MinisignPublicKey, UpdaterError> {
    let trimmed = pubkey_b64.trim();
    if trimmed.is_empty() {
        return Err(UpdaterError::InvalidPublicKey(
            "updater public key is empty".to_string(),
        ));
    }
    let decoded_file = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|e| UpdaterError::InvalidPublicKey(format!("pubkey is not valid base64: {e}")))?;
    let text = String::from_utf8(decoded_file)
        .map_err(|e| UpdaterError::InvalidPublicKey(format!("decoded pubkey is not UTF-8: {e}")))?;
    let body_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("untrusted comment:"))
        .ok_or_else(|| {
            UpdaterError::InvalidPublicKey("minisign pubkey missing key body line".to_string())
        })?;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(body_line)
        .map_err(|e| {
            UpdaterError::InvalidPublicKey(format!("minisign key body is not valid base64: {e}"))
        })?;
    if raw.len() != 42 || &raw[0..2] != b"Ed" {
        return Err(UpdaterError::InvalidPublicKey(
            "minisign public key must be 42 bytes starting with 'Ed'".to_string(),
        ));
    }
    let mut key_id = [0u8; 8];
    key_id.copy_from_slice(&raw[2..10]);
    if SYNTHETIC_KEY_IDS.contains(&key_id) {
        return Err(UpdaterError::InvalidPublicKey(format!(
            "synthetic placeholder minisign key ID {:02X?} is refused",
            key_id
        )));
    }
    let mut verifying_key = [0u8; 32];
    verifying_key.copy_from_slice(&raw[10..42]);
    // Confirm the 32 bytes represent a valid Ed25519 verifying key.
    VerifyingKey::from_bytes(&verifying_key)
        .map_err(|e| UpdaterError::InvalidPublicKey(format!("invalid Ed25519 key: {e}")))?;
    Ok(MinisignPublicKey {
        key_id,
        verifying_key,
    })
}

/// Validates `src-tauri/tauri.conf.json` updater configuration:
/// - `plugins.updater.pubkey` is present, decodes as a valid Ed25519 minisign
///   public key, and does not match any synthetic key ID.
/// - `plugins.updater.endpoints` is a non-empty array of valid HTTPS URLs.
pub fn validate_tauri_updater_config(
    tauri_conf_json: &str,
) -> Result<(MinisignPublicKey, Vec<String>), UpdaterError> {
    let root: serde_json::Value = serde_json::from_str(tauri_conf_json)
        .map_err(|e| UpdaterError::InvalidPublicKey(format!("invalid tauri.conf.json: {e}")))?;
    let updater = root
        .get("plugins")
        .and_then(|p| p.get("updater"))
        .ok_or_else(|| {
            UpdaterError::InvalidPublicKey(
                "missing plugins.updater section in tauri.conf.json".to_string(),
            )
        })?;
    let pubkey_raw = updater
        .get("pubkey")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            UpdaterError::InvalidPublicKey(
                "missing plugins.updater.pubkey in tauri.conf.json".to_string(),
            )
        })?;
    let pubkey = parse_minisign_pubkey(pubkey_raw)?;
    let endpoints_arr = updater
        .get("endpoints")
        .and_then(|v| v.as_array())
        .ok_or_else(|| {
            UpdaterError::InsecureUrl(
                "missing plugins.updater.endpoints in tauri.conf.json".to_string(),
            )
        })?;
    if endpoints_arr.is_empty() {
        return Err(UpdaterError::InsecureUrl(
            "plugins.updater.endpoints must not be empty".to_string(),
        ));
    }
    let mut endpoints = Vec::with_capacity(endpoints_arr.len());
    for entry in endpoints_arr {
        let raw = entry.as_str().ok_or_else(|| {
            UpdaterError::InsecureUrl(
                "plugins.updater.endpoints entries must be strings".to_string(),
            )
        })?;
        endpoints.push(validate_https_url(raw)?);
    }
    Ok((pubkey, endpoints))
}

/// Verifies a base64-encoded minisign `.sig` box (aligned with
/// `scripts/sign-updater-assets.mjs:verifyUpdaterSignature`).
///
/// When `content` is `Some(bytes)`, verifies both the payload signature (`Ed`
/// or `ED`/BLAKE2b-512) and the global signature over `sig || trusted_comment`.
/// When `content` is `None`, verifies key ID, trusted comment `file:`/`version:`
/// bindings, and the global signature.
pub fn verify_minisign_signature(
    content: Option<&[u8]>,
    expected_file: &str,
    expected_version: &str,
    sig_b64: &str,
    pubkey: &MinisignPublicKey,
) -> Result<(), UpdaterError> {
    let trimmed = sig_b64.trim();
    if trimmed.is_empty() {
        return Err(UpdaterError::InvalidSignature(
            "minisign signature is empty".to_string(),
        ));
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|e| UpdaterError::InvalidSignature(format!("signature is not base64: {e}")))?;
    let text = String::from_utf8(decoded)
        .map_err(|e| UpdaterError::InvalidSignature(format!("signature is not UTF-8: {e}")))?;
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() < 4
        || !lines[0].starts_with("untrusted comment:")
        || !lines[2].starts_with("trusted comment: ")
    {
        return Err(UpdaterError::InvalidSignature(
            "not a valid 4-line minisign signature box".to_string(),
        ));
    }
    let body = base64::engine::general_purpose::STANDARD
        .decode(lines[1].trim())
        .map_err(|e| {
            UpdaterError::InvalidSignature(format!("invalid minisign signature body base64: {e}"))
        })?;
    let global = base64::engine::general_purpose::STANDARD
        .decode(lines[3].trim())
        .map_err(|e| {
            UpdaterError::InvalidSignature(format!("invalid minisign global signature base64: {e}"))
        })?;
    if body.len() != 74 || global.len() != 64 {
        return Err(UpdaterError::InvalidSignature(
            "minisign signature body/global length mismatch".to_string(),
        ));
    }
    let alg = &body[0..2];
    if alg != b"Ed" && alg != b"ED" {
        return Err(UpdaterError::InvalidSignature(format!(
            "unsupported minisign algorithm {:?}",
            alg
        )));
    }
    if body[2..10] != pubkey.key_id {
        return Err(UpdaterError::InvalidSignature(
            "minisign signature key ID does not match trusted updater public key".to_string(),
        ));
    }
    let trusted = &lines[2]["trusted comment: ".len()..];
    let fields: Vec<&str> = trusted.split('\t').collect();
    let expected_file_field = format!("file:{expected_file}");
    let expected_version_field = format!("version:{expected_version}");
    if !fields.iter().any(|f| *f == expected_file_field) {
        return Err(UpdaterError::InvalidSignature(format!(
            "trusted comment missing {expected_file_field}"
        )));
    }
    if !fields.iter().any(|f| *f == expected_version_field) {
        return Err(UpdaterError::InvalidSignature(format!(
            "trusted comment missing {expected_version_field}"
        )));
    }

    let key = VerifyingKey::from_bytes(&pubkey.verifying_key)
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid verifying key: {e}")))?;
    let sig_bytes: [u8; 64] = body[10..74]
        .try_into()
        .map_err(|_| UpdaterError::InvalidSignature("signature slice mismatch".to_string()))?;
    let sig = Signature::from_bytes(&sig_bytes);

    if let Some(bytes) = content {
        if alg == b"ED" {
            let digest = Blake2b512::digest(bytes);
            key.verify(digest.as_slice(), &sig).map_err(|_| {
                UpdaterError::InvalidSignature(
                    "minisign prehashed Ed25519 signature mismatch".to_string(),
                )
            })?;
        } else {
            key.verify(bytes, &sig).map_err(|_| {
                UpdaterError::InvalidSignature("minisign Ed25519 signature mismatch".to_string())
            })?;
        }
    }

    let global_bytes: [u8; 64] = global
        .try_into()
        .map_err(|_| UpdaterError::InvalidSignature("global signature length error".to_string()))?;
    let global_sig = Signature::from_bytes(&global_bytes);
    let mut global_msg = Vec::with_capacity(64 + trusted.len());
    global_msg.extend_from_slice(&sig_bytes);
    global_msg.extend_from_slice(trusted.as_bytes());
    key.verify(&global_msg, &global_sig).map_err(|_| {
        UpdaterError::InvalidSignature(
            "minisign global signature over trusted comment failed".to_string(),
        )
    })?;

    Ok(())
}

/// Canonical byte payload signed for flat `UpdateManifest` documents.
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

/// Parses and validates a signed flat [`UpdateManifest`] JSON document.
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

/// Validates a parsed [`UpdateManifest`].
pub fn validate_manifest(
    manifest: &UpdateManifest,
    current_version: &str,
    subscribed_channel: ReleaseChannel,
    verifying_key_bytes: &[u8; 32],
) -> Result<ValidatedUpdate, UpdaterError> {
    let current = SemVer::parse(current_version)?;
    let candidate = SemVer::parse(&manifest.version)?;
    if candidate < current {
        return Err(UpdaterError::DowngradeRefused {
            current: current_version.to_string(),
            candidate: manifest.version.clone(),
        });
    }
    if !subscribed_channel.accepts(manifest.channel) {
        return Err(UpdaterError::ChannelMismatch {
            subscribed: subscribed_channel,
            manifest: manifest.channel,
        });
    }
    let sha256 = manifest.sha256.trim().to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(UpdaterError::InvalidSha256(manifest.sha256.clone()));
    }
    let url = validate_https_url(&manifest.url)?;
    let notes_url = match manifest.notes_url.as_deref() {
        Some(raw) => Some(validate_https_url(raw)?),
        None => None,
    };
    verify_manifest_signature(manifest, verifying_key_bytes)?;
    Ok(ValidatedUpdate {
        version: manifest.version.trim().to_string(),
        channel: manifest.channel,
        sha256,
        url,
        notes_url,
        signature_verified: true,
    })
}

/// Verifies a rolling channel manifest (`stable.json` / `beta.json`) produced
/// by `scripts/publish-channel-manifests.mjs` against `pubkey`.
pub fn verify_channel_manifest_json(
    json: &str,
    current_version: &str,
    subscribed_channel: ReleaseChannel,
    pubkey: &MinisignPublicKey,
) -> Result<ValidatedUpdate, UpdaterError> {
    let manifest: ChannelManifest =
        serde_json::from_str(json).map_err(|e| UpdaterError::InvalidManifestJson(e.to_string()))?;

    if manifest.waylode.schema != 1 {
        return Err(UpdaterError::InvalidManifestJson(format!(
            "unsupported waylode manifest schema {}",
            manifest.waylode.schema
        )));
    }
    if manifest.waylode.halted {
        return Err(UpdaterError::ReleaseHalted(
            manifest.waylode.halt_reason.clone(),
        ));
    }

    let manifest_channel = ReleaseChannel::parse(&manifest.waylode.channel)?;
    if !subscribed_channel.accepts(manifest_channel) {
        return Err(UpdaterError::ChannelMismatch {
            subscribed: subscribed_channel,
            manifest: manifest_channel,
        });
    }

    let meta_bytes = base64::engine::general_purpose::STANDARD
        .decode(manifest.waylode.meta.trim())
        .map_err(|e| {
            UpdaterError::InvalidSignature(format!("waylode.meta is not valid base64: {e}"))
        })?;
    let expected_meta_file = format!("Waylode_{}_update-meta.json", manifest.version.trim());
    verify_minisign_signature(
        Some(&meta_bytes),
        &expected_meta_file,
        manifest.version.trim(),
        &manifest.waylode.meta_sig,
        pubkey,
    )?;

    let meta: UpdateMeta = serde_json::from_slice(&meta_bytes)
        .map_err(|e| UpdaterError::InvalidManifestJson(format!("invalid update-meta JSON: {e}")))?;
    if meta.schema != 1 {
        return Err(UpdaterError::InvalidManifestJson(format!(
            "unsupported update-meta schema {}",
            meta.schema
        )));
    }
    if meta.version.trim() != manifest.version.trim() {
        return Err(UpdaterError::InvalidSignature(format!(
            "manifest version '{}' does not match signed metadata version '{}'",
            manifest.version, meta.version
        )));
    }
    if !meta
        .channels
        .iter()
        .any(|c| c.eq_ignore_ascii_case(subscribed_channel.as_str()))
    {
        return Err(UpdaterError::ChannelMismatch {
            subscribed: subscribed_channel,
            manifest: manifest_channel,
        });
    }

    let current = SemVer::parse(current_version)?;
    let candidate = SemVer::parse(&meta.version)?;
    if candidate < current {
        return Err(UpdaterError::DowngradeRefused {
            current: current_version.to_string(),
            candidate: meta.version.clone(),
        });
    }

    let notes_url = validate_https_url(&manifest.waylode.notes_url)?;
    if manifest.platforms.is_empty() {
        return Err(UpdaterError::InvalidManifestJson(
            "channel manifest contains no platforms".to_string(),
        ));
    }

    // Verify every platform entry's URL, signed SHA-256, and minisign .sig header.
    let mut selected_url: Option<String> = None;
    let mut selected_sha256: Option<String> = None;
    for (plat_key, plat_entry) in &manifest.platforms {
        let meta_plat = meta.platforms.get(plat_key).ok_or_else(|| {
            UpdaterError::InvalidSignature(format!(
                "platform '{plat_key}' not present in signed update-meta.json"
            ))
        })?;
        let sha256 = meta_plat.sha256.trim().to_ascii_lowercase();
        if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(UpdaterError::InvalidSha256(meta_plat.sha256.clone()));
        }
        let url = validate_https_url(&plat_entry.url)?;
        if !url.ends_with(&format!("/{}", meta_plat.file)) {
            return Err(UpdaterError::InvalidSignature(format!(
                "platform '{plat_key}' URL '{url}' does not match signed asset '{}'",
                meta_plat.file
            )));
        }
        verify_minisign_signature(
            None,
            &meta_plat.file,
            meta.version.trim(),
            &plat_entry.signature,
            pubkey,
        )?;
        if selected_url.is_none() {
            selected_url = Some(url);
            selected_sha256 = Some(sha256);
        }
    }

    Ok(ValidatedUpdate {
        version: meta.version.trim().to_string(),
        channel: manifest_channel,
        sha256: selected_sha256.unwrap_or_default(),
        url: selected_url.unwrap_or_default(),
        notes_url: Some(notes_url),
        signature_verified: true,
    })
}
