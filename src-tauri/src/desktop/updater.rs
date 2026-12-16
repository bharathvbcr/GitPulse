//! Signed auto-updater verifier, unified release channels (`stable` | `labs`),
//! deterministic staged rollouts, signed delta updates with full-payload
//! fallback, and launch-health automatic rollback supervisor.
//!
//! Security & privacy invariants:
//! - Persistent updater state lives at `~/.config/waylode/updater-state.json`
//!   with `0600` permissions and `O_NOFOLLOW` symlink refusal.
//! - The local random rollout seed is generated once on-device via `getrandom`
//!   and NEVER leaves the device in logs, errors, or HTTP requests.
//! - Zero PII in updater logs, error messages, or HTTP headers.
//! - Every update payload, detached `.sig`, and `waylode.meta` / `waylode.meta_sig`
//!   is cryptographically verified against the Minisign public key embedded in
//!   `tauri.conf.json`, binding `file:<name>` and `version:<version>`.
//! - Strict SemVer anti-downgrade refuses any candidate `<= CURRENT_VERSION` or
//!   `<= highest_verified_version` even if validly signed.
//! - URLs must be strict HTTPS pinned to the official GitHub Releases origin
//!   (`https://github.com/bharathvbcr/GitPulse/releases/download/`) or an
//!   enterprise `custom_update_base_url` configured in `policy.json`.
//! - Core exposes a clean channel-eligibility hook defaulting to `stable`;
//!   commercial/Labs builds register their entitlement verifier on that hook.

use base64::Engine;
use blake2::{Blake2b512, Digest as Blake2Digest};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest as Sha2Digest, Sha256};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

/// Official release download prefix enforced when no enterprise override is active.
pub const OFFICIAL_DOWNLOAD_BASE_URL: &str =
    "https://github.com/bharathvbcr/GitPulse/releases/download/";

/// Default stability window (seconds after `cmd_main_ready`) before a newly
/// installed version is promoted to healthy and its rollback snapshot cleared.
pub const DEFAULT_STABILITY_THRESHOLD_SECS: u64 = 15;

/// Number of consecutive failed launches before the supervisor automatically
/// restores the backed-up known-good bundle and skips the broken version.
pub const MAX_CONSECUTIVE_FAILED_LAUNCHES: u32 = 2;

/// Magic header for Waylode signed binary/block delta patches (`WLDP1\0`).
pub const DELTA_PATCH_MAGIC: &[u8; 6] = b"WLDP1\0";

/// Unified release channel for Waylode updates (`stable` or `labs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum ReleaseChannel {
    #[default]
    Stable,
    Labs,
}

/// Result of parsing a channel name, recording whether a legacy alias
/// (`beta` or `preview`) was migrated to `labs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelParseResult {
    pub channel: ReleaseChannel,
    pub migrated_from: Option<&'static str>,
}

impl ReleaseChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Labs => "labs",
        }
    }

    /// Parses a channel name, accepting legacy `beta` and `preview` aliases as
    /// read-only migration inputs mapping to `labs` with a deprecation warning.
    /// Rejects `nightly` and any unknown channel name.
    pub fn parse_with_migration(raw: &str) -> Result<ChannelParseResult, UpdaterError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stable" => Ok(ChannelParseResult {
                channel: Self::Stable,
                migrated_from: None,
            }),
            "labs" => Ok(ChannelParseResult {
                channel: Self::Labs,
                migrated_from: None,
            }),
            "beta" => {
                log::warn!(
                    target: "updater",
                    "deprecated release channel alias 'beta' migrated to 'labs'"
                );
                Ok(ChannelParseResult {
                    channel: Self::Labs,
                    migrated_from: Some("beta"),
                })
            }
            "preview" => {
                log::warn!(
                    target: "updater",
                    "deprecated release channel alias 'preview' migrated to 'labs'"
                );
                Ok(ChannelParseResult {
                    channel: Self::Labs,
                    migrated_from: Some("preview"),
                })
            }
            other => Err(UpdaterError::InvalidChannel(other.to_string())),
        }
    }

    pub fn parse(raw: &str) -> Result<Self, UpdaterError> {
        Self::parse_with_migration(raw).map(|r| r.channel)
    }

    /// Whether a build published on `manifest_channel` is eligible for a user
    /// subscribed to `self`. `stable` accepts only `stable`; `labs` accepts
    /// both `labs` and `stable` releases.
    pub fn accepts(self, manifest_channel: Self) -> bool {
        match self {
            Self::Stable => matches!(manifest_channel, Self::Stable),
            Self::Labs => true,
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

/// Decision returned by the pluggable channel-eligibility hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelEligibilityDecision {
    Allowed,
    FallbackToStable { reason: String },
}

/// Pluggable hook determining whether a requested release channel is eligible
/// in this edition. Core defaults to `stable` only; Labs builds register their
/// entitlement check at startup.
pub type ChannelEligibilityHook = fn(ReleaseChannel) -> ChannelEligibilityDecision;

pub fn default_channel_eligibility_hook(channel: ReleaseChannel) -> ChannelEligibilityDecision {
    match channel {
        ReleaseChannel::Stable => ChannelEligibilityDecision::Allowed,
        ReleaseChannel::Labs => ChannelEligibilityDecision::FallbackToStable {
            reason: "labs channel requires an eligible Waylode Labs build; falling back to stable"
                .to_string(),
        },
    }
}

fn channel_eligibility_registry() -> &'static RwLock<ChannelEligibilityHook> {
    static HOOK: OnceLock<RwLock<ChannelEligibilityHook>> = OnceLock::new();
    HOOK.get_or_init(|| RwLock::new(default_channel_eligibility_hook))
}

/// Registers an edition-specific channel eligibility hook (used by Labs builds
/// to gate the `labs` channel on active entitlement).
pub fn register_channel_eligibility_hook(hook: ChannelEligibilityHook) {
    if let Ok(mut guard) = channel_eligibility_registry().write() {
        *guard = hook;
    }
}

/// Evaluates channel eligibility through the registered hook.
pub fn check_channel_eligibility(channel: ReleaseChannel) -> ChannelEligibilityDecision {
    let hook = channel_eligibility_registry()
        .read()
        .map(|g| *g)
        .unwrap_or(default_channel_eligibility_hook);
    hook(channel)
}

/// Lightweight enterprise policy subset relevant to the updater.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdaterPolicy {
    #[serde(default)]
    pub updates_disabled: Option<bool>,
    #[serde(default)]
    pub pinned_channel: Option<String>,
    #[serde(default)]
    pub custom_update_base_url: Option<String>,
}

/// Outcome of loading optional enterprise `policy.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdaterPolicyOutcome {
    Absent,
    Loaded {
        policy: UpdaterPolicy,
        path: PathBuf,
    },
    Rejected {
        reason: String,
        path: PathBuf,
    },
}

fn default_policy_path() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        PathBuf::from("/Library/Application Support/Waylode/policy.json")
    }
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".to_string());
        PathBuf::from(base).join("Waylode").join("policy.json")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        PathBuf::from("/etc/waylode/policy.json")
    }
}

/// Loads optional enterprise `policy.json` from `path`. Fails closed on
/// malformed JSON or symlinked policy files.
pub fn load_updater_policy_from(path: &Path) -> UpdaterPolicyOutcome {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return UpdaterPolicyOutcome::Absent,
        Err(e) => {
            return UpdaterPolicyOutcome::Rejected {
                reason: format!("cannot stat policy file: {e}"),
                path: path.to_path_buf(),
            };
        }
        Ok(meta) if meta.file_type().is_symlink() => {
            return UpdaterPolicyOutcome::Rejected {
                reason: "refusing symlinked enterprise policy file".to_string(),
                path: path.to_path_buf(),
            };
        }
        Ok(_) => {}
    }
    let raw = match read_regular_file_string(path) {
        Ok(s) => s,
        Err(reason) => {
            return UpdaterPolicyOutcome::Rejected {
                reason,
                path: path.to_path_buf(),
            };
        }
    };
    let policy: UpdaterPolicy = match serde_json::from_str(&raw) {
        Ok(p) => p,
        Err(e) => {
            return UpdaterPolicyOutcome::Rejected {
                reason: format!("invalid policy JSON: {e}"),
                path: path.to_path_buf(),
            };
        }
    };
    if let Some(ref base) = policy.custom_update_base_url {
        if let Err(e) = validate_https_url(base) {
            return UpdaterPolicyOutcome::Rejected {
                reason: format!("invalid custom_update_base_url: {e}"),
                path: path.to_path_buf(),
            };
        }
    }
    if let Some(ref pinned) = policy.pinned_channel {
        if let Err(e) = ReleaseChannel::parse(pinned) {
            return UpdaterPolicyOutcome::Rejected {
                reason: format!("invalid pinned_channel: {e}"),
                path: path.to_path_buf(),
            };
        }
    }
    UpdaterPolicyOutcome::Loaded {
        policy,
        path: path.to_path_buf(),
    }
}

/// Loads the system enterprise `policy.json` if present.
pub fn load_updater_policy() -> UpdaterPolicyOutcome {
    load_updater_policy_from(&default_policy_path())
}

/// Private file I/O with `0600` permissions and `O_NOFOLLOW` symlink refusal.
pub fn read_regular_file_string(path: &Path) -> Result<String, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("stat failed: {e}"))?;
    if meta.file_type().is_symlink() {
        return Err("refusing to read symlink".to_string());
    }
    #[cfg(unix)]
    {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|e| format!("open failed: {e}"))?;
        let mut buf = String::new();
        file.read_to_string(&mut buf)
            .map_err(|e| format!("read failed: {e}"))?;
        Ok(buf)
    }
    #[cfg(not(unix))]
    {
        fs::read_to_string(path).map_err(|e| format!("read failed: {e}"))
    }
}

/// Atomically writes `bytes` to `path` with `0600` permissions on Unix and
/// refuses symlinks at both target and temporary staging paths.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err("refusing to overwrite symlink".to_string());
        }
    }
    let parent = path
        .parent()
        .ok_or_else(|| "target path has no parent directory".to_string())?;
    fs::create_dir_all(parent).map_err(|e| format!("create_dir_all failed: {e}"))?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("updater-state.json");
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).map_err(|e| format!("rng failed: {e}"))?;
    let tmp_path = parent.join(format!(".{file_name}.{}.tmp", hex_encode(&nonce)));

    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp_path)
            .map_err(|e| format!("create temp failed: {e}"))?;
        file.write_all(bytes)
            .map_err(|e| format!("write temp failed: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("sync temp failed: {e}"))?;
        drop(file);
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod temp failed: {e}"))?;
    }
    #[cfg(not(unix))]
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| format!("create temp failed: {e}"))?;
        file.write_all(bytes)
            .map_err(|e| format!("write temp failed: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("sync temp failed: {e}"))?;
        drop(file);
    }

    fs::rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("atomic rename failed: {e}")
    })
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_encode(&digest)
}

fn generate_rollout_seed() -> Result<String, UpdaterError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| UpdaterError::ConfigIo(format!("rng failed: {e}")))?;
    Ok(hex_encode(&bytes))
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Default config directory (`~/.config/waylode`).
pub fn default_updater_config_dir() -> Result<PathBuf, UpdaterError> {
    if let Some(dir) = crate::tool_config::default_config_dir() {
        return Ok(dir);
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|h| h.join(".config").join("waylode"))
        .ok_or_else(|| UpdaterError::ConfigIo("cannot resolve user config directory".to_string()))
}

/// Default path for persisted updater state (`~/.config/waylode/updater-state.json`).
pub fn default_updater_state_path() -> Result<PathBuf, UpdaterError> {
    default_updater_config_dir().map(|d| d.join("updater-state.json"))
}

/// Legacy channel file path (`~/.config/waylode/channel.json`) consulted only
/// as a read-only migration source when `updater-state.json` does not exist.
pub fn legacy_channel_path() -> Result<PathBuf, UpdaterError> {
    default_updater_config_dir().map(|d| d.join("channel.json"))
}

/// Pending update snapshot tracked across restart for launch-health rollback.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PendingUpdateState {
    pub previous_version: String,
    pub target_version: String,
    pub backup_path: String,
    pub install_path: String,
    pub failed_launch_count: u32,
    pub staged_at_epoch_secs: u64,
}

/// Structured non-PII event emitted when automatic rollback restores a
/// known-good bundle after consecutive failed launches.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RollbackRecoveryEvent {
    pub rolled_back_from: String,
    pub restored_version: String,
    pub failed_attempts: u32,
    pub recovered_at_epoch_secs: u64,
    pub reason: String,
}

/// Local updater state persisted atomically at `~/.config/waylode/updater-state.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdaterState {
    #[serde(default)]
    pub channel: ReleaseChannel,
    pub rollout_seed: String,
    #[serde(default)]
    pub highest_verified_version: Option<String>,
    #[serde(default)]
    pub skipped_versions: Vec<String>,
    #[serde(default)]
    pub pending_update: Option<PendingUpdateState>,
    #[serde(default)]
    pub last_recovery_event: Option<RollbackRecoveryEvent>,
}

#[derive(Debug, Clone, Deserialize)]
struct LegacyPersistedChannel {
    channel: ReleaseChannel,
}

/// Loads `~/.config/waylode/updater-state.json` (generating a local random
/// `rollout_seed` on first creation and migrating any legacy `channel.json`).
pub fn load_updater_state_from(path: &Path) -> Result<UpdaterState, UpdaterError> {
    if !path.exists() && fs::symlink_metadata(path).is_err() {
        let migrated_channel = path
            .parent()
            .map(|p| p.join("channel.json"))
            .and_then(|legacy| {
                if legacy.exists() {
                    read_regular_file_string(&legacy).ok().and_then(|raw| {
                        serde_json::from_str::<LegacyPersistedChannel>(raw.trim())
                            .map(|c| c.channel)
                            .ok()
                            .or_else(|| ReleaseChannel::parse(raw.trim()).ok())
                    })
                } else {
                    None
                }
            })
            .unwrap_or(ReleaseChannel::Stable);

        let state = UpdaterState {
            channel: migrated_channel,
            rollout_seed: generate_rollout_seed()?,
            highest_verified_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            skipped_versions: Vec::new(),
            pending_update: None,
            last_recovery_event: None,
        };
        save_updater_state_to(path, &state)?;
        return Ok(state);
    }

    let raw = read_regular_file_string(path).map_err(UpdaterError::ConfigIo)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        let state = UpdaterState {
            channel: ReleaseChannel::Stable,
            rollout_seed: generate_rollout_seed()?,
            highest_verified_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            skipped_versions: Vec::new(),
            pending_update: None,
            last_recovery_event: None,
        };
        save_updater_state_to(path, &state)?;
        return Ok(state);
    }
    let mut state: UpdaterState =
        serde_json::from_str(trimmed).map_err(|e| UpdaterError::ConfigIo(e.to_string()))?;
    if state.rollout_seed.len() != 64 || !state.rollout_seed.chars().all(|c| c.is_ascii_hexdigit())
    {
        state.rollout_seed = generate_rollout_seed()?;
        save_updater_state_to(path, &state)?;
    }
    Ok(state)
}

/// Persists `state` atomically to `path` with `0600` mode and `O_NOFOLLOW`.
pub fn save_updater_state_to(path: &Path, state: &UpdaterState) -> Result<(), UpdaterError> {
    let payload =
        serde_json::to_string_pretty(state).map_err(|e| UpdaterError::ConfigIo(e.to_string()))?;
    write_private_atomic(path, format!("{payload}\n").as_bytes()).map_err(UpdaterError::ConfigIo)
}

/// Resolves the effective channel after applying enterprise policy and the
/// edition's channel-eligibility hook.
pub fn resolve_effective_channel_with(
    state_path: &Path,
    outcome: &UpdaterPolicyOutcome,
    eligibility: impl Fn(ReleaseChannel) -> ChannelEligibilityDecision,
) -> Result<(ReleaseChannel, Option<String>), UpdaterError> {
    let requested = match outcome {
        UpdaterPolicyOutcome::Rejected { reason, .. } => {
            return Err(UpdaterError::UpdatesDisabledByPolicy(reason.clone()));
        }
        UpdaterPolicyOutcome::Loaded { policy, .. } => {
            if let Some(ref pinned) = policy.pinned_channel {
                ReleaseChannel::parse(pinned)?
            } else {
                load_updater_state_from(state_path)?.channel
            }
        }
        UpdaterPolicyOutcome::Absent => load_updater_state_from(state_path)?.channel,
    };

    match eligibility(requested) {
        ChannelEligibilityDecision::Allowed => Ok((requested, None)),
        ChannelEligibilityDecision::FallbackToStable { reason } => {
            Ok((ReleaseChannel::Stable, Some(reason)))
        }
    }
}

/// Persists a requested channel after validating enterprise policy and
/// channel eligibility.
pub fn save_channel_with_policy_and_eligibility(
    state_path: &Path,
    requested_raw: &str,
    outcome: &UpdaterPolicyOutcome,
    eligibility: impl Fn(ReleaseChannel) -> ChannelEligibilityDecision,
) -> Result<(ReleaseChannel, Option<String>), UpdaterError> {
    let parsed = ReleaseChannel::parse_with_migration(requested_raw)?;
    match outcome {
        UpdaterPolicyOutcome::Rejected { reason, .. } => {
            return Err(UpdaterError::UpdatesDisabledByPolicy(reason.clone()));
        }
        UpdaterPolicyOutcome::Loaded { policy, path } => {
            if policy.updates_disabled == Some(true) {
                return Err(UpdaterError::UpdatesDisabledByPolicy(format!(
                    "updates_disabled is true in '{}'",
                    path.display()
                )));
            }
            if let Some(ref pinned_raw) = policy.pinned_channel {
                let pinned = ReleaseChannel::parse(pinned_raw)?;
                return Err(UpdaterError::ChannelLockedByPolicy {
                    pinned,
                    reason: format!("pinned_channel is set in '{}'", path.display()),
                });
            }
        }
        UpdaterPolicyOutcome::Absent => {}
    }

    let (effective, fallback_reason) = match eligibility(parsed.channel) {
        ChannelEligibilityDecision::Allowed => (parsed.channel, None),
        ChannelEligibilityDecision::FallbackToStable { reason } => {
            (ReleaseChannel::Stable, Some(reason))
        }
    };

    let mut state = load_updater_state_from(state_path)?;
    state.channel = effective;
    save_updater_state_to(state_path, &state)?;

    let note = match (parsed.migrated_from, fallback_reason) {
        (Some(old), Some(fb)) => Some(format!(
            "deprecated channel '{old}' migrated to 'labs'; {fb}"
        )),
        (Some(old), None) => Some(format!("deprecated channel '{old}' migrated to 'labs'")),
        (None, Some(fb)) => Some(fb),
        (None, None) => None,
    };
    Ok((effective, note))
}

/// Parsed Minisign public key (`RW` + 8-byte key id + 32-byte Ed25519 key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MinisignPublicKey {
    pub key_id: [u8; 8],
    pub verifying_key: [u8; 32],
}

impl MinisignPublicKey {
    /// Parses either a base64-encoded Minisign public key (as stored in
    /// `tauri.conf.json` `plugins.updater.pubkey`) or a plain 2-line Minisign
    /// public key file.
    pub fn parse(raw: &str) -> Result<Self, UpdaterError> {
        let trimmed = raw.trim();
        let text = if trimmed.starts_with("untrusted comment:") {
            trimmed.to_string()
        } else {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(trimmed)
                .map_err(|e| {
                    UpdaterError::InvalidSignature(format!("invalid base64 pubkey: {e}"))
                })?;
            String::from_utf8(decoded).map_err(|e| {
                UpdaterError::InvalidSignature(format!("non-UTF-8 minisign pubkey: {e}"))
            })?
        };

        let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
        let comment = lines.next().ok_or_else(|| {
            UpdaterError::InvalidSignature("minisign pubkey missing untrusted comment".to_string())
        })?;
        if !comment.starts_with("untrusted comment:") {
            return Err(UpdaterError::InvalidSignature(
                "minisign pubkey line 1 must start with 'untrusted comment:'".to_string(),
            ));
        }
        let key_b64 = lines.next().ok_or_else(|| {
            UpdaterError::InvalidSignature("minisign pubkey missing key line".to_string())
        })?;
        let key_bytes = base64::engine::general_purpose::STANDARD
            .decode(key_b64)
            .map_err(|e| {
                UpdaterError::InvalidSignature(format!("invalid minisign pubkey base64: {e}"))
            })?;
        if key_bytes.len() != 42 || &key_bytes[0..2] != b"Ed" {
            return Err(UpdaterError::InvalidSignature(
                "invalid minisign pubkey header or length (expected 42 bytes starting with 'Ed')"
                    .to_string(),
            ));
        }
        let mut key_id = [0u8; 8];
        key_id.copy_from_slice(&key_bytes[2..10]);
        let mut verifying_key = [0u8; 32];
        verifying_key.copy_from_slice(&key_bytes[10..42]);
        Ok(Self {
            key_id,
            verifying_key,
        })
    }
}

/// Reads and parses `plugins.updater.pubkey` directly from `tauri.conf.json`.
pub fn embedded_updater_pubkey() -> Result<MinisignPublicKey, UpdaterError> {
    let conf: serde_json::Value = serde_json::from_str(include_str!("../../tauri.conf.json"))
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid tauri.conf.json: {e}")))?;
    let pubkey = conf
        .pointer("/plugins/updater/pubkey")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            UpdaterError::InvalidSignature(
                "tauri.conf.json missing plugins.updater.pubkey".to_string(),
            )
        })?;
    MinisignPublicKey::parse(pubkey)
}

/// Verified metadata extracted from a Minisign signature's trusted comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedMinisignSignature {
    pub trusted_comment: String,
    pub prehashed: bool,
}

/// Verifies a detached Minisign signature (raw 4-line text or base64-encoded
/// 4-line text as used in Tauri updater manifests) against `payload` and
/// `pubkey`, enforcing optional `file:<name>` and `version:<version>` bindings
/// in the signed trusted comment.
pub fn verify_minisign_signature(
    payload: &[u8],
    sig_raw: &str,
    pubkey: &MinisignPublicKey,
    expected_file: Option<&str>,
    expected_version: Option<&str>,
) -> Result<VerifiedMinisignSignature, UpdaterError> {
    let trimmed = sig_raw.trim();
    let text = if trimmed.starts_with("untrusted comment:") {
        trimmed.to_string()
    } else {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(trimmed)
            .map_err(|e| {
                UpdaterError::InvalidSignature(format!("invalid base64 minisign signature: {e}"))
            })?;
        String::from_utf8(decoded).map_err(|e| {
            UpdaterError::InvalidSignature(format!("non-UTF-8 minisign signature: {e}"))
        })?
    };

    let lines: Vec<&str> = text
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() < 4 {
        return Err(UpdaterError::InvalidSignature(
            "minisign signature must have 4 lines".to_string(),
        ));
    }
    if !lines[0].starts_with("untrusted comment:") {
        return Err(UpdaterError::InvalidSignature(
            "minisign signature line 1 missing untrusted comment".to_string(),
        ));
    }
    let sig_bin = base64::engine::general_purpose::STANDARD
        .decode(lines[1].trim())
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid signature body: {e}")))?;
    if sig_bin.len() != 74 {
        return Err(UpdaterError::InvalidSignature(
            "minisign signature body must be 74 bytes".to_string(),
        ));
    }
    let alg = &sig_bin[0..2];
    let prehashed = match alg {
        b"Ed" => false,
        b"ED" => true,
        _ => {
            return Err(UpdaterError::InvalidSignature(
                "unsupported minisign signature algorithm".to_string(),
            ));
        }
    };
    if sig_bin[2..10] != pubkey.key_id {
        return Err(UpdaterError::InvalidSignature(
            "minisign key_id mismatch".to_string(),
        ));
    }
    let mut sig_bytes = [0u8; 64];
    sig_bytes.copy_from_slice(&sig_bin[10..74]);

    let trusted_comment = lines[2]
        .strip_prefix("trusted comment:")
        .ok_or_else(|| {
            UpdaterError::InvalidSignature(
                "minisign signature line 3 missing trusted comment".to_string(),
            )
        })?
        .trim_start();

    let global_sig_bin = base64::engine::general_purpose::STANDARD
        .decode(lines[3].trim())
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid global signature: {e}")))?;
    let global_sig_arr: [u8; 64] = global_sig_bin.try_into().map_err(|_| {
        UpdaterError::InvalidSignature("minisign global signature must be 64 bytes".to_string())
    })?;

    let verifying_key = VerifyingKey::from_bytes(&pubkey.verifying_key)
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid Ed25519 pubkey: {e}")))?;
    let primary_sig = Signature::from_bytes(&sig_bytes);

    if prehashed {
        let digest = Blake2b512::digest(payload);
        verifying_key.verify(&digest, &primary_sig).map_err(|_| {
            UpdaterError::InvalidSignature("minisign prehashed signature mismatch".to_string())
        })?;
    } else {
        verifying_key.verify(payload, &primary_sig).map_err(|_| {
            UpdaterError::InvalidSignature("minisign signature mismatch".to_string())
        })?;
    }

    // Verify global signature over `sig_bytes || trusted_comment.as_bytes()`.
    let mut global_msg = Vec::with_capacity(64 + trusted_comment.len());
    global_msg.extend_from_slice(&sig_bytes);
    global_msg.extend_from_slice(trusted_comment.as_bytes());
    let global_sig = Signature::from_bytes(&global_sig_arr);
    verifying_key
        .verify(&global_msg, &global_sig)
        .map_err(|_| {
            UpdaterError::InvalidSignature(
                "minisign trusted comment signature mismatch".to_string(),
            )
        })?;

    // Enforce trusted-comment bindings (`file:<name>` and `version:<version>`).
    let tokens: Vec<&str> = trusted_comment.split_whitespace().collect();
    if let Some(expected_file) = expected_file {
        let want = format!("file:{expected_file}");
        if !tokens.iter().any(|t| *t == want) {
            return Err(UpdaterError::InvalidSignature(format!(
                "trusted comment missing binding '{want}'"
            )));
        }
    }
    if let Some(expected_version) = expected_version {
        let want = format!("version:{expected_version}");
        if !tokens.iter().any(|t| *t == want) {
            return Err(UpdaterError::InvalidSignature(format!(
                "trusted comment missing binding '{want}'"
            )));
        }
    }

    Ok(VerifiedMinisignSignature {
        trusted_comment: trusted_comment.to_string(),
        prehashed,
    })
}

/// Deterministic rollout percentage bucket in `0..100` computed from the
/// local-only random seed and target version.
pub fn rollout_bucket(seed: &str, version: &str) -> u8 {
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    hasher.update(b":");
    hasher.update(version.trim().as_bytes());
    let digest = hasher.finalize();
    let val = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    (val % 100) as u8
}

/// Returns true if `bucket` is admitted by `rollout_percent` (`0..=100`).
pub fn is_admitted_by_rollout(seed: &str, version: &str, rollout_percent: u8) -> bool {
    if rollout_percent == 0 {
        return false;
    }
    if rollout_percent >= 100 {
        return true;
    }
    rollout_bucket(seed, version) < rollout_percent
}

/// Delta patch format supported per platform.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeltaFormat {
    NsisDifferential,
    BinaryBlockDelta,
}

/// Signed delta update descriptor inside a channel manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeltaDescriptor {
    pub from_version: String,
    pub url: String,
    pub signature: String,
    pub sha256: String,
    pub format: DeltaFormat,
}

/// Staged rollout configuration inside `waylode.rollout`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RolloutConfig {
    pub percent: u8,
}

/// Per-platform signed metadata entry inside `waylode.meta`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaylodeMetaPlatform {
    pub file: String,
    pub sha256: String,
}

/// Signed metadata block inside `waylode.meta`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaylodeMeta {
    pub version: String,
    pub channels: Vec<ReleaseChannel>,
    #[serde(default)]
    pub min_supported: Option<String>,
    #[serde(default)]
    pub critical: bool,
    #[serde(default)]
    pub notes_sha256: Option<String>,
    #[serde(default)]
    pub sha256: BTreeMap<String, String>,
    #[serde(default)]
    pub platforms: BTreeMap<String, WaylodeMetaPlatform>,
}

/// Extension block carried inside Tauri channel manifests under `"waylode"`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaylodeManifestExt {
    #[serde(default)]
    pub channels: Vec<ReleaseChannel>,
    #[serde(default)]
    pub min_supported: Option<String>,
    #[serde(default)]
    pub critical: bool,
    #[serde(default)]
    pub halted: bool,
    #[serde(default)]
    pub rollout: Option<RolloutConfig>,
    #[serde(default)]
    pub notes_sha256: Option<String>,
    #[serde(default)]
    pub sha256: BTreeMap<String, String>,
    #[serde(default)]
    pub deltas: BTreeMap<String, DeltaDescriptor>,
    /// Canonical JSON string of [`WaylodeMeta`] signed by `meta_sig`.
    #[serde(default)]
    pub meta: Option<String>,
    /// Minisign signature over `meta` bytes binding `file:waylode.meta` and `version:<version>`.
    #[serde(default)]
    pub meta_sig: Option<String>,
}

/// Per-platform entry in a Tauri updater manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlatformManifestEntry {
    pub signature: String,
    pub url: String,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub delta: Option<DeltaDescriptor>,
}

/// Full Tauri updater channel manifest (`latest-stable.json` / `latest-labs.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelManifest {
    pub version: String,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub pub_date: Option<String>,
    pub platforms: BTreeMap<String, PlatformManifestEntry>,
    #[serde(default)]
    pub waylode: Option<WaylodeManifestExt>,
}

/// Verified release selected from a [`ChannelManifest`] for the current host.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedChannelRelease {
    pub version: String,
    pub channel: ReleaseChannel,
    pub target: String,
    pub url: String,
    pub signature: String,
    pub sha256: String,
    pub critical: bool,
    pub notes: Option<String>,
    pub pub_date: Option<String>,
    pub delta: Option<DeltaDescriptor>,
    pub meta_verified: bool,
}

/// Outcome of verifying and applying a delta patch or falling back to full payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeltaApplyOutcome {
    AppliedDelta {
        payload: Vec<u8>,
        sha256: String,
    },
    FellBackToFull {
        reason: String,
        payload: Vec<u8>,
        sha256: String,
    },
}

/// Active workspace workload snapshot consulted before prompting for restart.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BusyWorkloadSnapshot {
    pub active_build_leases: usize,
    pub active_agent_runs: usize,
    pub active_git_mutations: usize,
    pub ptyd_preserved_terminals: usize,
}

/// Busy-gated update restart decision.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateReadiness {
    pub version: String,
    pub channel: ReleaseChannel,
    pub ready_to_restart: bool,
    pub status: String,
    pub defer_reasons: Vec<String>,
    pub terminals_preserved_by_ptyd: bool,
    pub ptyd_note: String,
}

/// IPC payload returned by `cmd_updater_channel_status` and `cmd_updater_set_channel`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdaterChannelStatus {
    pub current_version: String,
    pub channel: String,
    pub config_path: String,
    pub ptyd_preserves_terminals: bool,
    pub policy_locked: bool,
    pub updates_disabled: bool,
    pub eligibility_note: Option<String>,
    pub install_method: String,
    pub in_app_supported: bool,
}

/// IPC payload returned by `cmd_updater_check`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdaterCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub checked: bool,
    pub channel: String,
    pub install_method: String,
    pub in_app_supported: bool,
    pub critical: bool,
    pub delta_available: bool,
    pub halted: bool,
    pub rollout_deferred: bool,
    pub release_url: String,
    pub notes: Option<String>,
    pub pub_date: Option<String>,
    pub error: Option<String>,
}

/// IPC payload returned by `cmd_updater_install`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdaterInstallResult {
    pub version: String,
    pub status: String,
    pub used_delta: bool,
    pub ready_to_restart: bool,
    pub defer_reasons: Vec<String>,
    pub ptyd_note: String,
    pub fallback_reason: Option<String>,
    pub error: Option<String>,
}

/// IPC payload returned by `cmd_updater_rollback_status`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdaterRollbackStatus {
    pub current_version: String,
    pub highest_verified_version: Option<String>,
    pub pending_target_version: Option<String>,
    pub pending_failed_launches: u32,
    pub skipped_versions: Vec<String>,
    pub last_recovery_event: Option<RollbackRecoveryEvent>,
    pub stability_threshold_secs: u64,
}

/// Errors produced by channel persistence, manifest verification, or rollback.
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
    MinSupportedViolation {
        current: String,
        min_supported: String,
    },
    ChannelMismatch {
        subscribed: ReleaseChannel,
        manifest: String,
    },
    InvalidSha256(String),
    InsecureUrl(String),
    UntrustedUrlOrigin {
        expected_base: String,
        actual: String,
    },
    InvalidSignature(String),
    ReleaseHalted(String),
    RolloutDeferred {
        version: String,
        percent: u8,
    },
    VersionSkipped(String),
    MissingPlatformTarget(String),
    DeltaApplyFailed(String),
    RollbackFailed(String),
    UpdatesDisabledByPolicy(String),
    ChannelLockedByPolicy {
        pinned: ReleaseChannel,
        reason: String,
    },
}

impl fmt::Display for UpdaterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidChannel(raw) => {
                write!(f, "invalid release channel '{raw}' (expected stable or labs)")
            }
            Self::ConfigIo(msg) => write!(f, "updater storage error: {msg}"),
            Self::InvalidManifestJson(msg) => write!(f, "malformed update manifest JSON: {msg}"),
            Self::InvalidVersion(ver) => write!(f, "invalid semver version '{ver}'"),
            Self::DowngradeRefused { current, candidate } => {
                write!(f, "refusing downgrade or replay from {current} to {candidate}")
            }
            Self::MinSupportedViolation {
                current,
                min_supported,
            } => write!(
                f,
                "current version {current} is below minimum supported version {min_supported}"
            ),
            Self::ChannelMismatch {
                subscribed,
                manifest,
            } => write!(
                f,
                "manifest channels [{manifest}] are not eligible for subscribed channel '{subscribed}'"
            ),
            Self::InvalidSha256(hex) => {
                write!(f, "invalid SHA-256 digest '{hex}' (expected 64 hex chars)")
            }
            Self::InsecureUrl(msg) => write!(f, "update URL rejected: {msg}"),
            Self::UntrustedUrlOrigin {
                expected_base,
                actual,
            } => write!(
                f,
                "update URL '{actual}' does not match allowed origin '{expected_base}'"
            ),
            Self::InvalidSignature(msg) => write!(f, "update signature verification failed: {msg}"),
            Self::ReleaseHalted(ver) => write!(f, "release {ver} is halted by kill switch"),
            Self::RolloutDeferred { version, percent } => {
                write!(f, "release {version} deferred by {percent}% staged rollout")
            }
            Self::VersionSkipped(ver) => {
                write!(f, "release {ver} is on local skip list after rollback")
            }
            Self::MissingPlatformTarget(t) => {
                write!(f, "manifest has no installer entry for target '{t}'")
            }
            Self::DeltaApplyFailed(msg) => write!(f, "delta patch failed: {msg}"),
            Self::RollbackFailed(msg) => write!(f, "rollback failed: {msg}"),
            Self::UpdatesDisabledByPolicy(reason) => {
                write!(f, "updates are disabled by enterprise policy: {reason}")
            }
            Self::ChannelLockedByPolicy { pinned, reason } => write!(
                f,
                "release channel is locked to '{pinned}' by enterprise policy: {reason}"
            ),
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

/// Validates that `raw` is a strict HTTPS URL pinned to `allowed_base_url`
/// (defaulting to [`OFFICIAL_DOWNLOAD_BASE_URL`]).
pub fn validate_pinned_update_url(
    raw: &str,
    allowed_base_url: Option<&str>,
) -> Result<String, UpdaterError> {
    let url = validate_https_url(raw)?;
    let base = allowed_base_url.unwrap_or(OFFICIAL_DOWNLOAD_BASE_URL);
    let normalized_base = validate_https_url(base)?;
    let parsed_url =
        Url::parse(&url).map_err(|e| UpdaterError::InsecureUrl(format!("malformed URL: {e}")))?;
    let parsed_base = Url::parse(&normalized_base)
        .map_err(|e| UpdaterError::InsecureUrl(format!("malformed base URL: {e}")))?;

    let same_origin = parsed_url.scheme() == parsed_base.scheme()
        && parsed_url.host_str() == parsed_base.host_str()
        && parsed_url.port_or_known_default() == parsed_base.port_or_known_default();
    let base_path = parsed_base.path().trim_end_matches('/');
    let url_path = parsed_url.path();
    let path_matches = if base_path.is_empty() {
        true
    } else {
        url_path == base_path
            || url_path
                .strip_prefix(base_path)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    if !(same_origin && path_matches) {
        return Err(UpdaterError::UntrustedUrlOrigin {
            expected_base: base.to_string(),
            actual: url,
        });
    }
    Ok(url)
}

fn validate_sha256_hex(raw: &str) -> Result<String, UpdaterError> {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.len() != 64 || !normalized.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(UpdaterError::InvalidSha256(raw.to_string()));
    }
    Ok(normalized)
}

/// Extracts the filename component from an HTTPS download URL for trusted-comment binding.
pub fn filename_from_url(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    parsed
        .path_segments()?
        .rfind(|s| !s.is_empty())
        .map(str::to_string)
}

/// Returns the Tauri platform target key for the current host.
pub fn current_platform_target() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "darwin-aarch64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "darwin-x86_64"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux-x86_64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "linux-aarch64"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "windows-x86_64"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "windows-aarch64"
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "aarch64"),
    )))]
    {
        "unknown"
    }
}

/// Returns whether the detected installation method supports in-app replacement.
/// Package-manager installs (`linux_deb`, `linux_rpm`) and `macos_translocated`
/// must show manual upgrade instructions instead.
pub fn supports_in_app_update(install_method: &str) -> bool {
    matches!(
        install_method,
        "macos_app" | "windows_installer" | "linux_appimage"
    )
}

/// Channel manifest endpoint URL for a channel (`stable` or `labs`).
pub fn channel_manifest_url(channel: ReleaseChannel, custom_base_url: Option<&str>) -> String {
    let filename = match channel {
        ReleaseChannel::Stable => "latest-stable.json",
        ReleaseChannel::Labs => "latest-labs.json",
    };
    if let Some(base) = custom_base_url {
        format!("{}/{}", base.trim_end_matches('/'), filename)
    } else {
        format!("https://github.com/bharathvbcr/GitPulse/releases/latest/download/{filename}")
    }
}

/// Validates a full [`ChannelManifest`] against current version, local state
/// (highest verified version, skip list, rollout seed), subscribed channel,
/// enterprise policy, and Minisign public key.
#[allow(clippy::too_many_arguments)]
pub fn verify_channel_manifest(
    manifest: &ChannelManifest,
    current_version: &str,
    state: &UpdaterState,
    subscribed_channel: ReleaseChannel,
    target: &str,
    pubkey: &MinisignPublicKey,
    policy_outcome: &UpdaterPolicyOutcome,
) -> Result<VerifiedChannelRelease, UpdaterError> {
    let mut effective_channel = subscribed_channel;
    let mut allowed_base_url: Option<&str> = None;

    match policy_outcome {
        UpdaterPolicyOutcome::Rejected { reason, .. } => {
            return Err(UpdaterError::UpdatesDisabledByPolicy(reason.clone()));
        }
        UpdaterPolicyOutcome::Loaded { policy, path } => {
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
                allowed_base_url = Some(base.as_str());
            }
        }
        UpdaterPolicyOutcome::Absent => {}
    }

    let candidate_ver = SemVer::parse(&manifest.version)?;
    let current_ver = SemVer::parse(current_version)?;

    // Strict anti-downgrade: reject equal or lower than running version.
    if candidate_ver <= current_ver {
        return Err(UpdaterError::DowngradeRefused {
            current: current_version.to_string(),
            candidate: manifest.version.clone(),
        });
    }

    // Strict anti-downgrade: reject equal or lower than highest previously verified version.
    if let Some(ref highest_raw) = state.highest_verified_version {
        if let Ok(highest_ver) = SemVer::parse(highest_raw) {
            if candidate_ver <= highest_ver {
                return Err(UpdaterError::DowngradeRefused {
                    current: highest_raw.clone(),
                    candidate: manifest.version.clone(),
                });
            }
        }
    }

    // Refuse broken versions previously rolled back on this machine.
    if state
        .skipped_versions
        .iter()
        .any(|v| v.trim() == manifest.version.trim())
    {
        return Err(UpdaterError::VersionSkipped(manifest.version.clone()));
    }

    let mut critical = false;
    let mut meta_verified = false;
    let mut ext_sha256_map: BTreeMap<String, String> = BTreeMap::new();
    let mut ext_delta: Option<DeltaDescriptor> = None;

    if let Some(ref ext) = manifest.waylode {
        // Kill switch takes precedence over everything.
        if ext.halted {
            return Err(UpdaterError::ReleaseHalted(manifest.version.clone()));
        }

        // Verify signed waylode.meta + waylode.meta_sig when present.
        if let Some(ref meta_raw) = ext.meta {
            let meta_sig = ext.meta_sig.as_deref().ok_or_else(|| {
                UpdaterError::InvalidSignature(
                    "waylode.meta present without waylode.meta_sig".to_string(),
                )
            })?;
            let meta_json = if meta_raw.trim_start().starts_with('{') {
                meta_raw.clone()
            } else {
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(meta_raw.trim())
                    .map_err(|e| {
                        UpdaterError::InvalidManifestJson(format!(
                            "invalid base64 waylode.meta: {e}"
                        ))
                    })?;
                String::from_utf8(decoded).map_err(|e| {
                    UpdaterError::InvalidManifestJson(format!("non-UTF-8 waylode.meta: {e}"))
                })?
            };
            let meta_file_name = format!("Waylode_{}_update-meta.json", manifest.version.trim());
            let sig_check = verify_minisign_signature(
                meta_json.as_bytes(),
                meta_sig,
                pubkey,
                Some("waylode.meta"),
                Some(manifest.version.trim()),
            )
            .or_else(|_| {
                verify_minisign_signature(
                    meta_json.as_bytes(),
                    meta_sig,
                    pubkey,
                    Some(&meta_file_name),
                    Some(manifest.version.trim()),
                )
            });
            sig_check?;
            let meta: WaylodeMeta = serde_json::from_str(&meta_json).map_err(|e| {
                UpdaterError::InvalidManifestJson(format!("invalid waylode.meta JSON: {e}"))
            })?;
            if meta.version.trim() != manifest.version.trim() {
                return Err(UpdaterError::InvalidSignature(
                    "waylode.meta version does not match manifest version".to_string(),
                ));
            }
            if !meta.channels.is_empty()
                && !meta.channels.iter().any(|c| effective_channel.accepts(*c))
            {
                let listed = meta
                    .channels
                    .iter()
                    .map(|c| c.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(UpdaterError::ChannelMismatch {
                    subscribed: effective_channel,
                    manifest: listed,
                });
            }
            if let Some(ref min_sup) = meta.min_supported {
                let min_ver = SemVer::parse(min_sup)?;
                if current_ver < min_ver {
                    return Err(UpdaterError::MinSupportedViolation {
                        current: current_version.to_string(),
                        min_supported: min_sup.clone(),
                    });
                }
            }
            if let (Some(expected_notes_sha), Some(notes_text)) =
                (meta.notes_sha256.as_deref(), manifest.notes.as_deref())
            {
                let expected = validate_sha256_hex(expected_notes_sha)?;
                let actual = sha256_hex(notes_text.as_bytes());
                if actual != expected {
                    return Err(UpdaterError::InvalidSignature(
                        "release notes SHA-256 mismatch against signed waylode.meta".to_string(),
                    ));
                }
            }
            critical = meta.critical;
            ext_sha256_map = meta.sha256;
            for (k, v) in meta.platforms {
                ext_sha256_map.entry(k).or_insert(v.sha256);
            }
            meta_verified = true;
        } else {
            // Un-meta-wrapped fields still enforce channel & min_supported.
            if !ext.channels.is_empty()
                && !ext.channels.iter().any(|c| effective_channel.accepts(*c))
            {
                let listed = ext
                    .channels
                    .iter()
                    .map(|c| c.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(UpdaterError::ChannelMismatch {
                    subscribed: effective_channel,
                    manifest: listed,
                });
            }
            if let Some(ref min_sup) = ext.min_supported {
                let min_ver = SemVer::parse(min_sup)?;
                if current_ver < min_ver {
                    return Err(UpdaterError::MinSupportedViolation {
                        current: current_version.to_string(),
                        min_supported: min_sup.clone(),
                    });
                }
            }
            critical = ext.critical;
            ext_sha256_map = ext.sha256.clone();
        }

        // Staged rollout gating (bypassed only when `critical == true`).
        if let Some(ref rollout) = ext.rollout {
            if !critical
                && !is_admitted_by_rollout(&state.rollout_seed, &manifest.version, rollout.percent)
            {
                return Err(UpdaterError::RolloutDeferred {
                    version: manifest.version.clone(),
                    percent: rollout.percent,
                });
            }
        }

        // Check for target delta descriptor in waylode.deltas.
        if let Some(delta) = ext.deltas.get(target) {
            if delta.from_version.trim() == current_version.trim() {
                ext_delta = Some(delta.clone());
            }
        }
    }

    let entry = manifest
        .platforms
        .get(target)
        .ok_or_else(|| UpdaterError::MissingPlatformTarget(target.to_string()))?;

    let url = validate_pinned_update_url(&entry.url, allowed_base_url)?;

    let sha256_raw = entry
        .sha256
        .as_deref()
        .or_else(|| ext_sha256_map.get(target).map(String::as_str))
        .ok_or_else(|| {
            UpdaterError::InvalidSha256(format!("missing SHA-256 digest for target '{target}'"))
        })?;
    let sha256 = validate_sha256_hex(sha256_raw)?;

    let delta = entry
        .delta
        .as_ref()
        .filter(|d| d.from_version.trim() == current_version.trim())
        .cloned()
        .or(ext_delta);

    if let Some(ref d) = delta {
        validate_pinned_update_url(&d.url, allowed_base_url)?;
        validate_sha256_hex(&d.sha256)?;
    }

    Ok(VerifiedChannelRelease {
        version: manifest.version.trim().to_string(),
        channel: effective_channel,
        target: target.to_string(),
        url,
        signature: entry.signature.clone(),
        sha256,
        critical,
        notes: manifest.notes.clone(),
        pub_date: manifest.pub_date.clone(),
        delta,
        meta_verified,
    })
}

/// Verifies a downloaded full installer payload against its Minisign `.sig`
/// (with `file:<name>` and `version:<version>` bindings) and expected SHA-256.
pub fn verify_downloaded_installer(
    payload: &[u8],
    release: &VerifiedChannelRelease,
    pubkey: &MinisignPublicKey,
) -> Result<(), UpdaterError> {
    let expected_file = filename_from_url(&release.url);
    verify_minisign_signature(
        payload,
        &release.signature,
        pubkey,
        expected_file.as_deref(),
        Some(&release.version),
    )?;
    let actual_sha = sha256_hex(payload);
    if actual_sha != release.sha256 {
        return Err(UpdaterError::InvalidSha256(format!(
            "installer digest mismatch: expected {}, got {actual_sha}",
            release.sha256
        )));
    }
    Ok(())
}

/// Builds a `WLDP1` binary/block delta patch from `base` to `target` using
/// fixed-size block matching (used for macOS/Linux AppImage delta generation
/// and testing).
pub fn create_block_delta(base: &[u8], target: &[u8], block_size: usize) -> Vec<u8> {
    let blk = block_size.max(64);
    let mut out = Vec::new();
    out.extend_from_slice(DELTA_PATCH_MAGIC);
    out.extend_from_slice(&(target.len() as u64).to_be_bytes());

    let mut pos = 0usize;
    while pos < target.len() {
        let end = (pos + blk).min(target.len());
        let chunk = &target[pos..end];
        if pos + chunk.len() <= base.len() && &base[pos..pos + chunk.len()] == chunk {
            // Op 0x01 = COPY(offset: u64, len: u32)
            out.push(0x01);
            out.extend_from_slice(&(pos as u64).to_be_bytes());
            out.extend_from_slice(&(chunk.len() as u32).to_be_bytes());
        } else {
            // Op 0x02 = INSERT(len: u32, bytes)
            out.push(0x02);
            out.extend_from_slice(&(chunk.len() as u32).to_be_bytes());
            out.extend_from_slice(chunk);
        }
        pos = end;
    }
    out
}

/// Applies a `WLDP1` binary/block delta patch to `base` bytes.
pub fn apply_block_delta(base: &[u8], patch: &[u8]) -> Result<Vec<u8>, UpdaterError> {
    if patch.len() < 14 || &patch[0..6] != DELTA_PATCH_MAGIC {
        return Err(UpdaterError::DeltaApplyFailed(
            "invalid delta patch header".to_string(),
        ));
    }
    let expected_len = u64::from_be_bytes(patch[6..14].try_into().unwrap()) as usize;
    let mut out = Vec::with_capacity(expected_len.min(64 * 1024 * 1024));
    let mut cursor = 14usize;

    while cursor < patch.len() {
        let op = patch[cursor];
        cursor += 1;
        match op {
            0x01 => {
                if cursor + 12 > patch.len() {
                    return Err(UpdaterError::DeltaApplyFailed(
                        "truncated COPY op".to_string(),
                    ));
                }
                let offset =
                    u64::from_be_bytes(patch[cursor..cursor + 8].try_into().unwrap()) as usize;
                let len =
                    u32::from_be_bytes(patch[cursor + 8..cursor + 12].try_into().unwrap()) as usize;
                cursor += 12;
                let end = offset
                    .checked_add(len)
                    .ok_or_else(|| UpdaterError::DeltaApplyFailed("COPY overflow".to_string()))?;
                if end > base.len() {
                    return Err(UpdaterError::DeltaApplyFailed(
                        "COPY range out of bounds".to_string(),
                    ));
                }
                out.extend_from_slice(&base[offset..end]);
            }
            0x02 => {
                if cursor + 4 > patch.len() {
                    return Err(UpdaterError::DeltaApplyFailed(
                        "truncated INSERT op".to_string(),
                    ));
                }
                let len =
                    u32::from_be_bytes(patch[cursor..cursor + 4].try_into().unwrap()) as usize;
                cursor += 4;
                let end = cursor
                    .checked_add(len)
                    .ok_or_else(|| UpdaterError::DeltaApplyFailed("INSERT overflow".to_string()))?;
                if end > patch.len() {
                    return Err(UpdaterError::DeltaApplyFailed(
                        "INSERT range out of bounds".to_string(),
                    ));
                }
                out.extend_from_slice(&patch[cursor..end]);
                cursor = end;
            }
            other => {
                return Err(UpdaterError::DeltaApplyFailed(format!(
                    "unknown delta opcode 0x{other:02x}"
                )));
            }
        }
    }

    if out.len() != expected_len {
        return Err(UpdaterError::DeltaApplyFailed(format!(
            "patched length {} does not match header length {expected_len}",
            out.len()
        )));
    }
    Ok(out)
}

/// Verifies a signed delta patch, applies it to `base_payload`, and checks the
/// post-patch full SHA-256 against `release.sha256`. On ANY delta signature
/// error, patch error, or post-patch SHA-256 mismatch, logs a non-PII warning
/// and falls back to `fetch_full_payload`, which is verified in full.
pub fn verify_and_apply_delta_or_fallback<F>(
    release: &VerifiedChannelRelease,
    base_payload: &[u8],
    delta_bytes: Option<&[u8]>,
    pubkey: &MinisignPublicKey,
    fetch_full_payload: F,
) -> Result<DeltaApplyOutcome, UpdaterError>
where
    F: FnOnce() -> Result<Vec<u8>, UpdaterError>,
{
    let fallback_reason = match (&release.delta, delta_bytes) {
        (Some(delta), Some(patch_bytes)) => {
            let delta_file = filename_from_url(&delta.url);
            let sig_ok = verify_minisign_signature(
                patch_bytes,
                &delta.signature,
                pubkey,
                delta_file.as_deref(),
                Some(&release.version),
            );
            match sig_ok {
                Err(e) => Some(format!("delta signature verification failed: {e}")),
                Ok(_) => {
                    let actual_delta_sha = sha256_hex(patch_bytes);
                    if actual_delta_sha != delta.sha256.to_ascii_lowercase() {
                        Some("delta SHA-256 mismatch".to_string())
                    } else {
                        match apply_block_delta(base_payload, patch_bytes) {
                            Err(e) => Some(format!("delta patch apply failed: {e}")),
                            Ok(reconstructed) => {
                                let post_sha = sha256_hex(&reconstructed);
                                if post_sha == release.sha256 {
                                    return Ok(DeltaApplyOutcome::AppliedDelta {
                                        payload: reconstructed,
                                        sha256: post_sha,
                                    });
                                }
                                Some(format!(
                                    "post-patch SHA-256 mismatch (expected {}, got {post_sha})",
                                    release.sha256
                                ))
                            }
                        }
                    }
                }
            }
        }
        (Some(_), None) => Some("delta payload unavailable".to_string()),
        (None, _) => Some("no delta available for current version".to_string()),
    };

    let reason = fallback_reason.unwrap_or_else(|| "delta skipped".to_string());
    log::warn!(
        target: "updater",
        "delta update unavailable for v{} ({reason}); falling back to full signed payload",
        release.version
    );
    let full_payload = fetch_full_payload()?;
    verify_downloaded_installer(&full_payload, release, pubkey)?;
    let sha256 = sha256_hex(&full_payload);
    Ok(DeltaApplyOutcome::FellBackToFull {
        reason,
        payload: full_payload,
        sha256,
    })
}

/// Copies a file or directory bundle recursively (refusing symlinks).
fn copy_bundle_recursive(src: &Path, dst: &Path) -> Result<(), UpdaterError> {
    let meta = fs::symlink_metadata(src)
        .map_err(|e| UpdaterError::RollbackFailed(format!("stat source failed: {e}")))?;
    if meta.file_type().is_symlink() {
        return Err(UpdaterError::RollbackFailed(
            "refusing to snapshot symlinked bundle".to_string(),
        ));
    }
    if meta.is_file() {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| UpdaterError::RollbackFailed(format!("mkdir failed: {e}")))?;
        }
        fs::copy(src, dst)
            .map_err(|e| UpdaterError::RollbackFailed(format!("copy file failed: {e}")))?;
        return Ok(());
    }
    if meta.is_dir() {
        fs::create_dir_all(dst)
            .map_err(|e| UpdaterError::RollbackFailed(format!("mkdir failed: {e}")))?;
        for entry in fs::read_dir(src)
            .map_err(|e| UpdaterError::RollbackFailed(format!("read_dir failed: {e}")))?
        {
            let entry = entry
                .map_err(|e| UpdaterError::RollbackFailed(format!("dir entry failed: {e}")))?;
            copy_bundle_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
        return Ok(());
    }
    Err(UpdaterError::RollbackFailed(
        "unsupported bundle entry type".to_string(),
    ))
}

fn remove_path_if_exists(path: &Path) -> Result<(), UpdaterError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(UpdaterError::RollbackFailed(format!("stat failed: {e}"))),
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path)
            .map_err(|e| UpdaterError::RollbackFailed(format!("remove_dir_all failed: {e}"))),
        Ok(_) => fs::remove_file(path)
            .map_err(|e| UpdaterError::RollbackFailed(format!("remove_file failed: {e}"))),
    }
}

/// Snapshots the known-good bundle at `install_path` into `backup_dir` and
/// atomically persists pending-update state (`0600`, `O_NOFOLLOW`) before
/// invoking `tauri-plugin-updater` install.
pub fn prepare_rollback_snapshot(
    state_path: &Path,
    current_version: &str,
    target_version: &str,
    install_path: &Path,
    backup_dir: &Path,
) -> Result<PendingUpdateState, UpdaterError> {
    let backup_path = backup_dir.join(format!("rollback-{}", current_version.trim()));
    remove_path_if_exists(&backup_path)?;
    copy_bundle_recursive(install_path, &backup_path)?;

    let pending = PendingUpdateState {
        previous_version: current_version.trim().to_string(),
        target_version: target_version.trim().to_string(),
        backup_path: backup_path.to_string_lossy().into_owned(),
        install_path: install_path.to_string_lossy().into_owned(),
        failed_launch_count: 0,
        staged_at_epoch_secs: now_epoch_secs(),
    };

    let mut state = load_updater_state_from(state_path)?;
    state.pending_update = Some(pending.clone());
    save_updater_state_to(state_path, &state)?;
    Ok(pending)
}

/// Clears a staged pending-update record and removes its backup snapshot when
/// an update fails before installation completes.
pub fn clear_pending_rollback(state_path: &Path) -> Result<(), UpdaterError> {
    let mut state = load_updater_state_from(state_path)?;
    if let Some(pending) = state.pending_update.take() {
        let _ = remove_path_if_exists(Path::new(&pending.backup_path));
        save_updater_state_to(state_path, &state)?;
    }
    Ok(())
}

/// Action taken by the launch-health supervisor during early startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchHealthStartupAction {
    NoPendingUpdate,
    MonitoringPending {
        target_version: String,
        attempt: u32,
    },
    RolledBack(RollbackRecoveryEvent),
}

/// Runs early on startup: if a pending update exists, increments its
/// consecutive failed-launch counter atomically. Once `failed_launch_count`
/// reaches [`MAX_CONSECUTIVE_FAILED_LAUNCHES`] (2), automatically restores
/// the backed-up known-good bundle, adds the broken version to the local skip
/// list, records a non-PII [`RollbackRecoveryEvent`], and clears pending state.
pub fn check_launch_health_on_startup(
    state_path: &Path,
) -> Result<LaunchHealthStartupAction, UpdaterError> {
    let mut state = load_updater_state_from(state_path)?;
    let Some(mut pending) = state.pending_update.clone() else {
        return Ok(LaunchHealthStartupAction::NoPendingUpdate);
    };

    pending.failed_launch_count = pending.failed_launch_count.saturating_add(1);

    if pending.failed_launch_count >= MAX_CONSECUTIVE_FAILED_LAUNCHES {
        let backup = PathBuf::from(&pending.backup_path);
        let install = PathBuf::from(&pending.install_path);
        if !backup.exists() {
            return Err(UpdaterError::RollbackFailed(
                "rollback backup snapshot is missing".to_string(),
            ));
        }
        remove_path_if_exists(&install)?;
        copy_bundle_recursive(&backup, &install)?;
        let _ = remove_path_if_exists(&backup);

        if !state
            .skipped_versions
            .iter()
            .any(|v| v == &pending.target_version)
        {
            state.skipped_versions.push(pending.target_version.clone());
        }

        let event = RollbackRecoveryEvent {
            rolled_back_from: pending.target_version.clone(),
            restored_version: pending.previous_version.clone(),
            failed_attempts: pending.failed_launch_count,
            recovered_at_epoch_secs: now_epoch_secs(),
            reason: format!(
                "new version failed to reach healthy launch {} consecutive times",
                pending.failed_launch_count
            ),
        };
        state.pending_update = None;
        state.last_recovery_event = Some(event.clone());
        save_updater_state_to(state_path, &state)?;
        log::warn!(
            target: "updater",
            "launch-health rollback restored v{} after {} failed launch(es) of v{}",
            event.restored_version,
            event.failed_attempts,
            event.rolled_back_from
        );
        return Ok(LaunchHealthStartupAction::RolledBack(event));
    }

    state.pending_update = Some(pending.clone());
    save_updater_state_to(state_path, &state)?;
    Ok(LaunchHealthStartupAction::MonitoringPending {
        target_version: pending.target_version,
        attempt: pending.failed_launch_count,
    })
}

/// Marks `running_version` healthy after `cmd_main_ready` fires and the
/// stability window elapses: updates `highest_verified_version`, deletes the
/// backup snapshot, and clears pending rollback state.
pub fn mark_launch_healthy(state_path: &Path, running_version: &str) -> Result<bool, UpdaterError> {
    let mut state = load_updater_state_from(state_path)?;
    let had_pending = state.pending_update.is_some();

    if let Some(pending) = state.pending_update.take() {
        let _ = remove_path_if_exists(Path::new(&pending.backup_path));
    }

    let running_ver = SemVer::parse(running_version)?;
    let should_advance = match state.highest_verified_version.as_deref() {
        None => true,
        Some(prev) => SemVer::parse(prev).map(|p| running_ver > p).unwrap_or(true),
    };
    if should_advance {
        state.highest_verified_version = Some(running_version.trim().to_string());
    }

    if had_pending || should_advance {
        save_updater_state_to(state_path, &state)?;
    }
    Ok(had_pending)
}

/// Configured stability threshold in seconds (`WAYLODE_UPDATER_STABILITY_SECS`
/// override for integration tests, defaulting to 15s).
pub fn configured_stability_threshold_secs() -> u64 {
    std::env::var("WAYLODE_UPDATER_STABILITY_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_STABILITY_THRESHOLD_SECS)
}

static LAUNCH_HEALTH_ARMED: AtomicBool = AtomicBool::new(false);

/// Called from `desktop::hibernate::main_ready` when `cmd_main_ready` fires.
/// Arms a one-shot background timer for the stability threshold (default 15s);
/// if the process stays alive past the threshold, marks the running version
/// healthy and clears rollback state.
pub fn notify_main_ready_for_launch_health() {
    if LAUNCH_HEALTH_ARMED.swap(true, AtomicOrdering::SeqCst) {
        return;
    }
    let threshold_secs = configured_stability_threshold_secs();
    let Ok(state_path) = default_updater_state_path() else {
        return;
    };
    let running_version = env!("CARGO_PKG_VERSION").to_string();
    std::thread::Builder::new()
        .name("waylode-launch-health".to_string())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(threshold_secs));
            match mark_launch_healthy(&state_path, &running_version) {
                Ok(true) => {
                    log::info!(
                        target: "updater",
                        "launch-health verified v{} after {}s stability window; rollback snapshot cleared",
                        running_version,
                        threshold_secs
                    );
                }
                Ok(false) => {}
                Err(e) => {
                    log::warn!(
                        target: "updater",
                        "launch-health state finalization failed: {e}"
                    );
                }
            }
        })
        .ok();
}

/// Evaluates whether the app may prompt to restart and apply an update,
/// deferring while active builds, agent runs, or git mutations hold leases.
/// Live terminals managed by `waylode-ptyd` survive restart and do NOT block.
pub fn evaluate_update_readiness_with_policy(
    version: &str,
    channel: ReleaseChannel,
    workload: &BusyWorkloadSnapshot,
    outcome: &UpdaterPolicyOutcome,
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
        UpdaterPolicyOutcome::Rejected { reason, .. } => Some(format!(
            "enterprise policy failed validation (failing closed): {reason}"
        )),
        UpdaterPolicyOutcome::Loaded { policy, path } if policy.updates_disabled == Some(true) => {
            Some(format!(
                "updates disabled by enterprise policy '{}'",
                path.display()
            ))
        }
        _ => None,
    };
    if let Some(reason) = policy_block_reason {
        return UpdateReadiness {
            version: version.to_string(),
            channel,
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
        version: version.to_string(),
        channel,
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

/// Returns the IPC channel status snapshot using the default state file,
/// enterprise policy, and registered channel-eligibility hook.
pub fn channel_status() -> Result<UpdaterChannelStatus, UpdaterError> {
    let state_path = default_updater_state_path()?;
    let policy = load_updater_policy();
    let install_method = crate::updates::detect_install_method();
    if let UpdaterPolicyOutcome::Rejected { ref reason, .. } = policy {
        return Ok(UpdaterChannelStatus {
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            channel: ReleaseChannel::Stable.as_str().to_string(),
            config_path: state_path.to_string_lossy().into_owned(),
            ptyd_preserves_terminals: true,
            policy_locked: true,
            updates_disabled: true,
            eligibility_note: Some(format!("enterprise policy rejected: {reason}")),
            install_method: install_method.to_string(),
            in_app_supported: supports_in_app_update(install_method),
        });
    }
    let (policy_locked, updates_disabled) = match &policy {
        UpdaterPolicyOutcome::Loaded { policy, .. } => (
            policy.pinned_channel.is_some(),
            policy.updates_disabled == Some(true),
        ),
        UpdaterPolicyOutcome::Rejected { .. } => (true, true),
        UpdaterPolicyOutcome::Absent => (false, false),
    };
    let (channel, eligibility_note) =
        resolve_effective_channel_with(&state_path, &policy, check_channel_eligibility)?;
    Ok(UpdaterChannelStatus {
        current_version: env!("CARGO_PKG_VERSION").to_string(),
        channel: channel.as_str().to_string(),
        config_path: state_path.to_string_lossy().into_owned(),
        ptyd_preserves_terminals: true,
        policy_locked,
        updates_disabled,
        eligibility_note,
        install_method: install_method.to_string(),
        in_app_supported: supports_in_app_update(install_method),
    })
}

/// Updates the persisted release channel and returns the resulting status.
pub fn set_channel(channel_raw: &str) -> Result<UpdaterChannelStatus, UpdaterError> {
    let state_path = default_updater_state_path()?;
    let policy = load_updater_policy();
    let (_effective, note) = save_channel_with_policy_and_eligibility(
        &state_path,
        channel_raw,
        &policy,
        check_channel_eligibility,
    )?;
    let mut status = channel_status()?;
    if note.is_some() {
        status.eligibility_note = note;
    }
    Ok(status)
}

/// Returns the current launch-health & rollback supervisor status for IPC.
pub fn rollback_status() -> Result<UpdaterRollbackStatus, UpdaterError> {
    let state_path = default_updater_state_path()?;
    let state = load_updater_state_from(&state_path)?;
    Ok(UpdaterRollbackStatus {
        current_version: env!("CARGO_PKG_VERSION").to_string(),
        highest_verified_version: state.highest_verified_version,
        pending_target_version: state
            .pending_update
            .as_ref()
            .map(|p| p.target_version.clone()),
        pending_failed_launches: state
            .pending_update
            .as_ref()
            .map(|p| p.failed_launch_count)
            .unwrap_or(0),
        skipped_versions: state.skipped_versions,
        last_recovery_event: state.last_recovery_event,
        stability_threshold_secs: configured_stability_threshold_secs(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn test_minisign_keypair() -> (SigningKey, MinisignPublicKey, String) {
        let signing = SigningKey::from_bytes(&[42u8; 32]);
        let verifying = signing.verifying_key().to_bytes();
        let key_id = [0x57, 0x41, 0x59, 0x4c, 0x4f, 0x44, 0x45, 0x01];
        let mut raw_key = Vec::with_capacity(42);
        raw_key.extend_from_slice(b"Ed");
        raw_key.extend_from_slice(&key_id);
        raw_key.extend_from_slice(&verifying);
        let pub_text = format!(
            "untrusted comment: minisign public key: test\n{}\n",
            base64::engine::general_purpose::STANDARD.encode(&raw_key)
        );
        let pub_b64 = base64::engine::general_purpose::STANDARD.encode(pub_text.as_bytes());
        let pubkey = MinisignPublicKey {
            key_id,
            verifying_key: verifying,
        };
        (signing, pubkey, pub_b64)
    }

    fn sign_minisign(
        signing: &SigningKey,
        key_id: &[u8; 8],
        payload: &[u8],
        file_name: &str,
        version: &str,
        prehashed: bool,
    ) -> String {
        let sig = if prehashed {
            let digest = Blake2b512::digest(payload);
            signing.sign(&digest)
        } else {
            signing.sign(payload)
        };
        let sig_bytes = sig.to_bytes();
        let mut sig_bin = Vec::with_capacity(74);
        sig_bin.extend_from_slice(if prehashed { b"ED" } else { b"Ed" });
        sig_bin.extend_from_slice(key_id);
        sig_bin.extend_from_slice(&sig_bytes);

        let trusted_comment = format!("timestamp:1760000000\tfile:{file_name}\tversion:{version}");
        let mut global_msg = Vec::with_capacity(64 + trusted_comment.len());
        global_msg.extend_from_slice(&sig_bytes);
        global_msg.extend_from_slice(trusted_comment.as_bytes());
        let global_sig = signing.sign(&global_msg).to_bytes();

        let text = format!(
            "untrusted comment: signature from waylode test key\n{}\ntrusted comment: {}\n{}\n",
            base64::engine::general_purpose::STANDARD.encode(&sig_bin),
            trusted_comment,
            base64::engine::general_purpose::STANDARD.encode(&global_sig)
        );
        base64::engine::general_purpose::STANDARD.encode(text.as_bytes())
    }

    fn make_signed_manifest(
        signing: &SigningKey,
        pubkey: &MinisignPublicKey,
        version: &str,
        channels: Vec<ReleaseChannel>,
        installer_bytes: &[u8],
        halted: bool,
        rollout_percent: Option<u8>,
        delta: Option<DeltaDescriptor>,
    ) -> ChannelManifest {
        let file_name = format!("Waylode_{version}_aarch64.app.tar.gz");
        let url = format!("{OFFICIAL_DOWNLOAD_BASE_URL}v{version}/{file_name}");
        let installer_sha = sha256_hex(installer_bytes);
        let sig = sign_minisign(
            signing,
            &pubkey.key_id,
            installer_bytes,
            &file_name,
            version,
            true,
        );
        let notes = format!("Release notes for {version}");

        let mut sha_map = BTreeMap::new();
        sha_map.insert("darwin-aarch64".to_string(), installer_sha.clone());

        let meta = WaylodeMeta {
            version: version.to_string(),
            channels: channels.clone(),
            min_supported: Some("0.1.0".to_string()),
            critical: false,
            notes_sha256: Some(sha256_hex(notes.as_bytes())),
            sha256: sha_map.clone(),
            platforms: BTreeMap::new(),
        };
        let meta_json = serde_json::to_string(&meta).unwrap();
        let meta_sig = sign_minisign(
            signing,
            &pubkey.key_id,
            meta_json.as_bytes(),
            "waylode.meta",
            version,
            false,
        );

        let mut platforms = BTreeMap::new();
        platforms.insert(
            "darwin-aarch64".to_string(),
            PlatformManifestEntry {
                signature: sig,
                url,
                sha256: Some(installer_sha),
                delta,
            },
        );

        ChannelManifest {
            version: version.to_string(),
            notes: Some(notes.clone()),
            pub_date: Some("2026-12-01T00:00:00Z".to_string()),
            platforms,
            waylode: Some(WaylodeManifestExt {
                channels,
                min_supported: Some("0.1.0".to_string()),
                critical: false,
                halted,
                rollout: rollout_percent.map(|percent| RolloutConfig { percent }),
                notes_sha256: Some(sha256_hex(notes.as_bytes())),
                sha256: sha_map,
                deltas: BTreeMap::new(),
                meta: Some(meta_json),
                meta_sig: Some(meta_sig),
            }),
        }
    }

    fn test_state(seed: &str, highest: Option<&str>) -> UpdaterState {
        UpdaterState {
            channel: ReleaseChannel::Stable,
            rollout_seed: seed.to_string(),
            highest_verified_version: highest.map(str::to_string),
            skipped_versions: Vec::new(),
            pending_update: None,
            last_recovery_event: None,
        }
    }

    #[test]
    fn embedded_pubkey_in_tauri_conf_parses_cleanly() {
        let pk = embedded_updater_pubkey().expect("tauri.conf.json pubkey must parse");
        assert_eq!(pk.verifying_key.len(), 32);
    }

    #[test]
    fn channel_parsing_unifies_stable_and_labs_and_migrates_legacy_aliases() {
        assert_eq!(
            ReleaseChannel::parse_with_migration("stable").unwrap(),
            ChannelParseResult {
                channel: ReleaseChannel::Stable,
                migrated_from: None
            }
        );
        assert_eq!(
            ReleaseChannel::parse_with_migration("labs").unwrap(),
            ChannelParseResult {
                channel: ReleaseChannel::Labs,
                migrated_from: None
            }
        );
        assert_eq!(
            ReleaseChannel::parse_with_migration("beta").unwrap(),
            ChannelParseResult {
                channel: ReleaseChannel::Labs,
                migrated_from: Some("beta")
            }
        );
        assert_eq!(
            ReleaseChannel::parse_with_migration("preview").unwrap(),
            ChannelParseResult {
                channel: ReleaseChannel::Labs,
                migrated_from: Some("preview")
            }
        );
        assert!(matches!(
            ReleaseChannel::parse_with_migration("nightly"),
            Err(UpdaterError::InvalidChannel(_))
        ));
    }

    #[test]
    fn rejects_tampered_payload_or_invalid_signature_and_trusted_comment_mismatch() {
        let (signing, pubkey, pub_b64) = test_minisign_keypair();
        assert_eq!(MinisignPublicKey::parse(&pub_b64).unwrap(), pubkey);

        let installer = b"signed-waylode-installer-bytes-v0.3.0";
        let manifest = make_signed_manifest(
            &signing,
            &pubkey,
            "0.3.0",
            vec![ReleaseChannel::Stable],
            installer,
            false,
            Some(100),
            None,
        );
        let state = test_state(&"11".repeat(32), Some("0.2.0"));
        let verified = verify_channel_manifest(
            &manifest,
            "0.2.0",
            &state,
            ReleaseChannel::Stable,
            "darwin-aarch64",
            &pubkey,
            &UpdaterPolicyOutcome::Absent,
        )
        .expect("valid manifest must pass");
        assert!(verified.meta_verified);
        verify_downloaded_installer(installer, &verified, &pubkey).expect("valid payload passes");

        // Tampered installer bytes must fail signature verification.
        let mut tampered = installer.to_vec();
        tampered[0] ^= 0xff;
        assert!(matches!(
            verify_downloaded_installer(&tampered, &verified, &pubkey),
            Err(UpdaterError::InvalidSignature(_))
        ));

        // Wrong version binding in trusted comment must fail.
        let mut wrong_ver = verified.clone();
        wrong_ver.version = "0.3.1".to_string();
        assert!(matches!(
            verify_downloaded_installer(installer, &wrong_ver, &pubkey),
            Err(UpdaterError::InvalidSignature(_))
        ));
    }

    #[test]
    fn rejects_downgrade_or_replay_even_when_validly_signed() {
        let (signing, pubkey, _) = test_minisign_keypair();
        let payload = b"signed-older-release";
        let older = make_signed_manifest(
            &signing,
            &pubkey,
            "0.2.0",
            vec![ReleaseChannel::Stable],
            payload,
            false,
            Some(100),
            None,
        );
        let state = test_state(&"22".repeat(32), Some("0.2.5"));

        // Equal to current version -> DowngradeRefused.
        assert!(matches!(
            verify_channel_manifest(
                &older,
                "0.2.0",
                &state,
                ReleaseChannel::Stable,
                "darwin-aarch64",
                &pubkey,
                &UpdaterPolicyOutcome::Absent,
            ),
            Err(UpdaterError::DowngradeRefused { .. })
        ));

        // Higher than current (0.2.1 > 0.2.0) but lower than highest_verified (0.2.5) -> DowngradeRefused.
        let replay = make_signed_manifest(
            &signing,
            &pubkey,
            "0.2.4",
            vec![ReleaseChannel::Stable],
            payload,
            false,
            Some(100),
            None,
        );
        assert!(matches!(
            verify_channel_manifest(
                &replay,
                "0.2.0",
                &state,
                ReleaseChannel::Stable,
                "darwin-aarch64",
                &pubkey,
                &UpdaterPolicyOutcome::Absent,
            ),
            Err(UpdaterError::DowngradeRefused { .. })
        ));
    }

    #[test]
    fn enforces_halted_kill_switch_and_deterministic_rollout_bucketing() {
        let (signing, pubkey, _) = test_minisign_keypair();
        let payload = b"installer-v0.4.0";

        // Halted release is always rejected.
        let halted = make_signed_manifest(
            &signing,
            &pubkey,
            "0.4.0",
            vec![ReleaseChannel::Stable],
            payload,
            true,
            Some(100),
            None,
        );
        let state = test_state(&"33".repeat(32), Some("0.2.0"));
        assert!(matches!(
            verify_channel_manifest(
                &halted,
                "0.2.0",
                &state,
                ReleaseChannel::Stable,
                "darwin-aarch64",
                &pubkey,
                &UpdaterPolicyOutcome::Absent,
            ),
            Err(UpdaterError::ReleaseHalted(_))
        ));

        // 0% rollout admits nobody; 100% admits everyone; 25% is deterministic per seed.
        let zero_pct = make_signed_manifest(
            &signing,
            &pubkey,
            "0.4.0",
            vec![ReleaseChannel::Stable],
            payload,
            false,
            Some(0),
            None,
        );
        assert!(matches!(
            verify_channel_manifest(
                &zero_pct,
                "0.2.0",
                &state,
                ReleaseChannel::Stable,
                "darwin-aarch64",
                &pubkey,
                &UpdaterPolicyOutcome::Absent,
            ),
            Err(UpdaterError::RolloutDeferred { percent: 0, .. })
        ));

        let mut admitted_25 = 0usize;
        for i in 0u32..400 {
            let seed = sha256_hex(&i.to_be_bytes());
            let b1 = rollout_bucket(&seed, "0.4.0");
            let b2 = rollout_bucket(&seed, "0.4.0");
            assert_eq!(
                b1, b2,
                "rollout bucket must be deterministic for same seed+version"
            );
            if is_admitted_by_rollout(&seed, "0.4.0", 25) {
                admitted_25 += 1;
            }
            assert!(!is_admitted_by_rollout(&seed, "0.4.0", 0));
            assert!(is_admitted_by_rollout(&seed, "0.4.0", 100));
        }
        assert!(
            (60..=140).contains(&admitted_25),
            "25% rollout over 400 seeds should admit ~100, got {admitted_25}"
        );
    }

    #[test]
    fn verifies_signed_delta_and_falls_back_to_full_on_mismatch() {
        let (signing, pubkey, _) = test_minisign_keypair();
        let base_payload = vec![b'A'; 4096];
        let mut target_payload = base_payload.clone();
        target_payload[512..600].fill(b'Z');

        let patch_bytes = create_block_delta(&base_payload, &target_payload, 256);
        assert!(patch_bytes.len() < target_payload.len());

        let delta_file = "Waylode_0.2.0_to_0.3.0_aarch64.delta";
        let delta_url = format!("{OFFICIAL_DOWNLOAD_BASE_URL}v0.3.0/{delta_file}");
        let delta_sig = sign_minisign(
            &signing,
            &pubkey.key_id,
            &patch_bytes,
            delta_file,
            "0.3.0",
            true,
        );
        let delta_desc = DeltaDescriptor {
            from_version: "0.2.0".to_string(),
            url: delta_url,
            signature: delta_sig,
            sha256: sha256_hex(&patch_bytes),
            format: DeltaFormat::BinaryBlockDelta,
        };

        let manifest = make_signed_manifest(
            &signing,
            &pubkey,
            "0.3.0",
            vec![ReleaseChannel::Stable],
            &target_payload,
            false,
            Some(100),
            Some(delta_desc),
        );
        let state = test_state(&"44".repeat(32), Some("0.2.0"));
        let verified = verify_channel_manifest(
            &manifest,
            "0.2.0",
            &state,
            ReleaseChannel::Stable,
            "darwin-aarch64",
            &pubkey,
            &UpdaterPolicyOutcome::Absent,
        )
        .unwrap();

        // Happy path: delta applies cleanly without invoking full fallback.
        let outcome = verify_and_apply_delta_or_fallback(
            &verified,
            &base_payload,
            Some(&patch_bytes),
            &pubkey,
            || panic!("full payload should not be fetched when delta verifies"),
        )
        .unwrap();
        assert!(matches!(outcome, DeltaApplyOutcome::AppliedDelta { .. }));

        // Tampered delta bytes trigger automatic fallback to verified full payload.
        let mut bad_patch = patch_bytes.clone();
        bad_patch[0] ^= 0x01;
        let fallback = verify_and_apply_delta_or_fallback(
            &verified,
            &base_payload,
            Some(&bad_patch),
            &pubkey,
            || Ok(target_payload.clone()),
        )
        .unwrap();
        assert!(matches!(fallback, DeltaApplyOutcome::FellBackToFull { .. }));
    }

    #[test]
    fn launch_health_rolls_back_after_two_failed_launches_and_clears_on_healthy_launch() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("updater-state.json");
        let backup_dir = dir.path().join("backups");
        let install_path = dir.path().join("Waylode.app");
        fs::create_dir_all(&install_path).unwrap();
        fs::write(install_path.join("version.txt"), b"0.2.0-known-good").unwrap();

        // Snapshot known-good bundle before installing 0.3.0.
        let pending =
            prepare_rollback_snapshot(&state_path, "0.2.0", "0.3.0", &install_path, &backup_dir)
                .unwrap();
        assert_eq!(pending.failed_launch_count, 0);

        // Simulate installer replacing the bundle with broken 0.3.0.
        fs::write(install_path.join("version.txt"), b"0.3.0-broken").unwrap();

        // 1st failed launch: increments counter to 1, monitors pending.
        let first = check_launch_health_on_startup(&state_path).unwrap();
        assert_eq!(
            first,
            LaunchHealthStartupAction::MonitoringPending {
                target_version: "0.3.0".to_string(),
                attempt: 1
            }
        );

        // 2nd consecutive failed launch: automatically restores 0.2.0 and skips 0.3.0.
        let second = check_launch_health_on_startup(&state_path).unwrap();
        let LaunchHealthStartupAction::RolledBack(event) = second else {
            panic!("expected automatic rollback on 2nd failed launch");
        };
        assert_eq!(event.rolled_back_from, "0.3.0");
        assert_eq!(event.restored_version, "0.2.0");
        assert_eq!(event.failed_attempts, 2);
        assert_eq!(
            fs::read(install_path.join("version.txt")).unwrap(),
            b"0.2.0-known-good"
        );

        let reloaded = load_updater_state_from(&state_path).unwrap();
        assert!(reloaded.pending_update.is_none());
        assert!(reloaded.skipped_versions.contains(&"0.3.0".to_string()));
        assert_eq!(reloaded.last_recovery_event, Some(event));

        // Healthy launch clears pending state and advances highest_verified_version.
        prepare_rollback_snapshot(&state_path, "0.2.0", "0.3.1", &install_path, &backup_dir)
            .unwrap();
        check_launch_health_on_startup(&state_path).unwrap();
        assert!(mark_launch_healthy(&state_path, "0.3.1").unwrap());
        let after_healthy = load_updater_state_from(&state_path).unwrap();
        assert!(after_healthy.pending_update.is_none());
        assert_eq!(
            after_healthy.highest_verified_version.as_deref(),
            Some("0.3.1")
        );
    }

    #[test]
    fn state_persists_with_0600_and_refuses_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("updater-state.json");
        let state = load_updater_state_from(&path).unwrap();
        assert_eq!(state.channel, ReleaseChannel::Stable);
        assert_eq!(state.rollout_seed.len(), 64);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);

            let link = dir.path().join("state-link.json");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(load_updater_state_from(&link).is_err());
            assert!(save_updater_state_to(&link, &state).is_err());
        }
    }

    #[test]
    fn core_default_eligibility_hook_falls_back_from_labs_to_stable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("updater-state.json");
        let (effective, note) = save_channel_with_policy_and_eligibility(
            &path,
            "labs",
            &UpdaterPolicyOutcome::Absent,
            default_channel_eligibility_hook,
        )
        .unwrap();
        assert_eq!(effective, ReleaseChannel::Stable);
        assert!(note.is_some());
    }
}
