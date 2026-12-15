//! Native Rust updater engine built on existing workspace crates (`reqwest`
//! with `rustls-no-provider`, `ed25519-dalek`, `sha2`, and `tokio`) — zero new
//! crate dependencies and zero coupling to `tauri-plugin-updater`.
//!
//! Architecture & security invariants:
//! - Canonical release channels: `stable` and `labs`. Legacy `beta` and
//!   `preview` strings are mapped to `labs` ONLY during read-only config
//!   migration (`channel.json` / `policy.json`) and rejected in newly generated
//!   manifests.
//! - Atomic `0600` persistence with `O_NOFOLLOW` symlink refusal for
//!   `~/.config/waylode/channel.json` and `~/.config/waylode/updater-state.json`.
//! - Full Minisign Ed25519 signature verification (both pure `Ed` and
//!   BLAKE2b-512 prehashed `ED` modes) plus global signature verification over
//!   trusted comments (`file:<name>` and `version:<version>`).
//! - Signed `waylode.meta` + `waylode.meta_sig` verification, streaming SHA-256
//!   verification before staging, strict SemVer anti-downgrade (`<= current` or
//!   `<= last_healthy_version` -> `UpdaterError::DowngradeRefused`), HTTPS-only
//!   origin-pinned URLs, `waylode.halted`, enterprise `policy.json`, and local
//!   deterministic staged rollout bucketing (`sha256(install_id || version) % 100`).
//! - Optional signed binary delta (`WLDP1`) with automatic fallback to full
//!   signed payload on any mismatch or verification failure.
//! - Platform-specific atomic bundle swap (macOS `.app.tar.gz`, Linux AppImage,
//!   Windows NSIS/MSI silent handoff), safe TAR extraction rejecting path
//!   traversal and symlink escapes, and never invoking `sudo`.
//! - Launch-health & automatic rollback supervisor: confirms health only after
//!   `cmd_main_ready` plus the stability window (default 15 s); after two failed
//!   launches, restores the previous known-good bundle atomically and adds the
//!   broken version to the local skip list.
//! - Zero PII in logs or HTTP requests: `install_id` is local-only and never
//!   logged or transmitted.

use crate::enterprise_policy::{load_enterprise_policy, PolicyLoadOutcome};
use base64::Engine as _;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

/// Canonical GitHub repository whose releases update manifests may point at.
pub const DEFAULT_RELEASE_REPO: &str = "bharathvbcr/GitPulse";

/// Rolling release tag holding `stable.json` and `labs.json`.
pub const UPDATE_CHANNELS_TAG: &str = "update-channels";

/// Current running Waylode version.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Default startup stability window (seconds) after `cmd_main_ready` before an
/// applied update is marked healthy.
pub const DEFAULT_STABILITY_WINDOW_SECS: u64 = 15;

/// Number of failed launches before automatic rollback restores `.prev`.
pub const MAX_FAILED_LAUNCHES_BEFORE_ROLLBACK: u32 = 2;

/// Schema version for `updater-state.json`.
pub const UPDATER_STATE_SCHEMA_VERSION: u32 = 1;

/// Schema version for `waylode` manifest extension and `SignedUpdateMeta`.
pub const WAYLODE_MANIFEST_SCHEMA: u32 = 1;

/// Maximum config/state file size (1 MiB).
const MAX_STATE_FILE_BYTES: u64 = 1024 * 1024;

/// Maximum manifest JSON response size (2 MiB).
const MAX_MANIFEST_BYTES: usize = 2 * 1024 * 1024;

/// Maximum downloaded installer payload size (512 MiB).
const MAX_PAYLOAD_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum extracted archive bytes (1 GiB).
const MAX_EXTRACTED_BYTES: u64 = 1024 * 1024 * 1024;

/// Maximum entries in an extracted `.tar` archive.
const MAX_TAR_ENTRIES: usize = 20_000;

/// HTTP connect timeout for updater requests.
const UPDATER_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// HTTP total timeout for manifest fetch.
const MANIFEST_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// HTTP total timeout for installer download.
const DOWNLOAD_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);

/// Environment override for `~/.config/waylode` (hermetic tests).
pub const WAYLODE_CONFIG_DIR_ENV: &str = "WAYLODE_CONFIG_DIR";

/// Magic header for zero-dependency binary delta patches (`WLDP1`).
pub const DELTA_MAGIC: &[u8; 5] = b"WLDP1";

/// Embedded `tauri.conf.json` for extracting `plugins.updater.pubkey`.
const EMBEDDED_TAURI_CONF: &str = include_str!("../../tauri.conf.json");

// ---------------------------------------------------------------------------
// Canonical Release Channel
// ---------------------------------------------------------------------------

/// Canonical release channel for Waylode updates (`stable` or `labs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum ReleaseChannel {
    #[default]
    Stable,
    Labs,
}

impl ReleaseChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Labs => "labs",
        }
    }

    /// Strict canonical parser: accepts only `"stable"` or `"labs"`.
    /// Rejects legacy `"beta"` and `"preview"` so newly generated manifests
    /// and channel-write APIs cannot emit deprecated channel names.
    pub fn parse(raw: &str) -> Result<Self, UpdaterError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stable" => Ok(Self::Stable),
            "labs" => Ok(Self::Labs),
            other => Err(UpdaterError::InvalidChannel(other.to_string())),
        }
    }

    /// Read-only config migration parser: maps legacy `"beta"` and `"preview"`
    /// values in existing `channel.json` or `policy.json` files to `Labs`.
    pub fn parse_migrating_legacy(raw: &str) -> Result<Self, UpdaterError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stable" => Ok(Self::Stable),
            "labs" | "beta" | "preview" => Ok(Self::Labs),
            other => Err(UpdaterError::InvalidChannel(other.to_string())),
        }
    }

    /// Whether a release published on `manifest_channel` is eligible for a
    /// client subscribed to `self`. `stable` accepts only `stable`; `labs`
    /// accepts both `labs` and `stable` releases.
    pub fn accepts(self, manifest_channel: Self) -> bool {
        match self {
            Self::Stable => matches!(manifest_channel, Self::Stable),
            Self::Labs => true,
        }
    }

    /// Manifest filename on the `update-channels` rolling release.
    pub fn manifest_filename(self) -> &'static str {
        match self {
            Self::Stable => "stable.json",
            Self::Labs => "labs.json",
        }
    }

    /// Default HTTPS manifest URL for this channel.
    pub fn default_manifest_url(self) -> String {
        format!(
            "https://github.com/{DEFAULT_RELEASE_REPO}/releases/download/{UPDATE_CHANNELS_TAG}/{}",
            self.manifest_filename()
        )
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

// ---------------------------------------------------------------------------
// Channel Eligibility Seam (Core vs Labs Boundary)
// ---------------------------------------------------------------------------

/// Extension seam allowing downstream distributions (`bharathvbcr/GitPulse-labs`)
/// to enforce entitlement checks for the `labs` channel while keeping core
/// `bharathvbcr/GitPulse` free of Labs-only entitlement or account logic.
pub trait ChannelEligibility: Send + Sync {
    fn check_channel(&self, channel: ReleaseChannel) -> Result<(), UpdaterError>;
}

/// Core eligibility policy in `bharathvbcr/GitPulse`: defaults to `stable` and
/// imposes no Labs-only entitlement gate.
#[derive(Debug, Clone, Copy, Default)]
pub struct CoreChannelEligibility;

impl ChannelEligibility for CoreChannelEligibility {
    fn check_channel(&self, _channel: ReleaseChannel) -> Result<(), UpdaterError> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Errors produced by channel persistence, manifest verification, download,
/// archive extraction, platform apply, or rollback supervision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdaterError {
    InvalidChannel(String),
    ChannelNotEntitled(String),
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
    InvalidSha256(String),
    InsecureUrl(String),
    OffOriginUrl(String),
    InvalidSignature(String),
    InvalidPublicKey(String),
    UpdatesDisabledByPolicy(String),
    ChannelLockedByPolicy {
        pinned: ReleaseChannel,
        reason: String,
    },
    CustomUpdateUrlMismatch {
        expected_base: String,
        actual: String,
    },
    ReleaseHalted(String),
    RolloutDeferred {
        bucket: u8,
        percent: u8,
    },
    VersionSkipped(String),
    TargetNotFound(String),
    Network(String),
    DeltaFailed(String),
    ArchiveSafety(String),
    ApplyFailed(String),
    UnsupportedInstallMethod(String),
    RollbackFailed(String),
}

impl fmt::Display for UpdaterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidChannel(raw) => {
                write!(f, "invalid release channel '{raw}' (expected stable or labs)")
            }
            Self::ChannelNotEntitled(reason) => {
                write!(f, "release channel access denied: {reason}")
            }
            Self::ConfigIo(msg) => write!(f, "updater storage error: {msg}"),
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
            Self::OffOriginUrl(msg) => write!(f, "off-origin update URL rejected: {msg}"),
            Self::InvalidSignature(msg) => {
                write!(f, "update signature verification failed: {msg}")
            }
            Self::InvalidPublicKey(msg) => write!(f, "invalid updater public key: {msg}"),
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
            Self::ReleaseHalted(reason) => {
                if reason.is_empty() {
                    write!(f, "release is halted on this channel")
                } else {
                    write!(f, "release is halted on this channel: {reason}")
                }
            }
            Self::RolloutDeferred { bucket, percent } => write!(
                f,
                "staged rollout deferred (bucket {bucket} >= rollout {percent}%)"
            ),
            Self::VersionSkipped(ver) => {
                write!(f, "version {ver} is on the local rollback skip list")
            }
            Self::TargetNotFound(target) => {
                write!(f, "update manifest has no payload for target '{target}'")
            }
            Self::Network(msg) => write!(f, "updater network error: {msg}"),
            Self::DeltaFailed(msg) => write!(f, "binary delta verification/apply failed: {msg}"),
            Self::ArchiveSafety(msg) => write!(f, "archive safety check failed: {msg}"),
            Self::ApplyFailed(msg) => write!(f, "failed to apply staged update: {msg}"),
            Self::UnsupportedInstallMethod(method) => write!(
                f,
                "in-app update apply is not supported for install method '{method}'"
            ),
            Self::RollbackFailed(msg) => write!(f, "automatic rollback failed: {msg}"),
        }
    }
}

impl std::error::Error for UpdaterError {}

// ---------------------------------------------------------------------------
// Manifest & Metadata Data Structures
// ---------------------------------------------------------------------------

/// Signed channel manifest (`stable.json` or `labs.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelManifest {
    pub version: String,
    pub notes: String,
    #[serde(default)]
    pub pub_date: Option<String>,
    pub platforms: BTreeMap<String, PlatformEntry>,
    pub waylode: WaylodeManifestBlock,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlatformEntry {
    pub signature: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RolloutConfig {
    pub percent: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaylodeManifestBlock {
    pub schema: u32,
    pub channel: ReleaseChannel,
    pub halted: bool,
    #[serde(default)]
    pub halt_reason: String,
    pub rollout: RolloutConfig,
    pub notes_url: String,
    pub meta: String,
    pub meta_sig: String,
}

/// Signed update metadata embedded as base64 in `waylode.meta` and signed by
/// `waylode.meta_sig`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedUpdateMeta {
    pub schema: u32,
    pub version: String,
    pub channels: Vec<ReleaseChannel>,
    #[serde(default)]
    pub min_supported: Option<String>,
    #[serde(default)]
    pub critical: bool,
    pub notes_sha256: String,
    pub platforms: BTreeMap<String, SignedPlatformMeta>,
    #[serde(default)]
    pub deltas: BTreeMap<String, Vec<SignedDeltaEntry>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedPlatformMeta {
    pub file: String,
    pub sha256: String,
}

/// Optional signed binary delta entry matching a verified base SHA-256 to the
/// target payload SHA-256.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedDeltaEntry {
    pub from_version: String,
    pub from_sha256: String,
    pub to_sha256: String,
    pub file: String,
    pub url: String,
    pub signature: String,
    pub delta_sha256: String,
}

/// Verified update candidate produced after full cryptographic & policy checks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifiedManifestUpdate {
    pub version: String,
    pub channel: ReleaseChannel,
    pub target: String,
    pub file: String,
    pub sha256: String,
    pub url: String,
    pub signature: String,
    pub notes: String,
    pub notes_url: String,
    pub critical: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_supported: Option<String>,
    pub signature_verified: bool,
    pub deltas: Vec<SignedDeltaEntry>,
}

// ---------------------------------------------------------------------------
// Busy-Workload Deferral & IPC Response Types
// ---------------------------------------------------------------------------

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

/// IPC status snapshot for `cmd_updater_channel_status` and `cmd_updater_set_channel`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdaterChannelStatus {
    pub current_version: String,
    pub channel: ReleaseChannel,
    pub config_path: String,
    pub ptyd_preserves_terminals: bool,
    pub policy_locked: bool,
    pub updates_disabled: bool,
}

/// IPC response for `cmd_updater_check`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdaterCheckResponse {
    pub current_version: String,
    pub channel: ReleaseChannel,
    pub checked: bool,
    pub update_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes_url: Option<String>,
    pub critical: bool,
    pub halted: bool,
    pub rollout_deferred: bool,
    pub install_method: String,
    pub in_app_supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// IPC response for `cmd_updater_install`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdaterInstallResponse {
    pub installed: bool,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_version: Option<String>,
    pub used_delta: bool,
    pub ready_to_restart: bool,
    pub defer_reasons: Vec<String>,
    pub terminals_preserved_by_ptyd: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// IPC response for `cmd_updater_rollback_status`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdaterRollbackStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_healthy_version: Option<String>,
    pub has_pending_update: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_version: Option<String>,
    pub skipped_versions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_rollback: Option<RollbackNotice>,
}

// ---------------------------------------------------------------------------
// Persisted Updater State & Rollback Supervisor Types
// ---------------------------------------------------------------------------

/// On-disk pending update state stored in `~/.config/waylode/updater-state.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingUpdate {
    pub target_version: String,
    pub previous_version: String,
    pub channel: ReleaseChannel,
    pub installed_path: String,
    pub backup_path: String,
    pub launch_attempts: u32,
    pub failed_launches: u32,
    pub launch_in_progress: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_ready_at_epoch_secs: Option<u64>,
    #[serde(default = "default_stability_window_secs")]
    pub stability_window_secs: u64,
}

fn default_stability_window_secs() -> u64 {
    DEFAULT_STABILITY_WINDOW_SECS
}

/// User-facing recovery notice emitted after an automatic rollback.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RollbackNotice {
    pub failed_version: String,
    pub restored_version: String,
    pub failed_launches: u32,
    pub rolled_back_at_epoch_secs: u64,
    pub reason: String,
}

/// On-disk state persisted atomically (`0600`, `O_NOFOLLOW`, zero PII) in
/// `~/.config/waylode/updater-state.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdaterState {
    pub schema_version: u32,
    /// Local random identifier used ONLY for deterministic staged-rollout
    /// bucketing (`sha256(install_id || version) % 100`). Never logged or sent.
    pub install_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_healthy_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_update: Option<PendingUpdate>,
    #[serde(default)]
    pub skipped_versions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_rollback: Option<RollbackNotice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_windows_installer: Option<String>,
}

impl UpdaterState {
    pub fn new_random() -> Result<Self, UpdaterError> {
        let mut raw = [0u8; 16];
        getrandom::fill(&mut raw)
            .map_err(|e| UpdaterError::ConfigIo(format!("failed to generate install_id: {e}")))?;
        Ok(Self {
            schema_version: UPDATER_STATE_SCHEMA_VERSION,
            install_id: hex_encode(&raw),
            last_healthy_version: None,
            pending_update: None,
            skipped_versions: Vec::new(),
            last_rollback: None,
            previous_windows_installer: None,
        })
    }
}

/// Result of running launch supervision on startup or after a crash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchSupervisionOutcome {
    NoPendingUpdate,
    PendingVerification {
        target_version: String,
        launch_attempts: u32,
        failed_launches: u32,
    },
    RolledBack(RollbackNotice),
}

// ---------------------------------------------------------------------------
// Private Atomic File I/O (`0600`, `O_NOFOLLOW`)
// ---------------------------------------------------------------------------

/// Resolves `~/.config/waylode` (respecting `WAYLODE_CONFIG_DIR` for tests).
pub fn default_waylode_config_dir() -> Result<PathBuf, UpdaterError> {
    if let Ok(override_dir) = std::env::var(WAYLODE_CONFIG_DIR_ENV) {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed).join("waylode"));
        }
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| {
            UpdaterError::ConfigIo("cannot resolve user config directory".to_string())
        })?;
    Ok(home.join(".config").join("waylode"))
}

pub fn default_channel_path() -> Result<PathBuf, UpdaterError> {
    Ok(default_waylode_config_dir()?.join("channel.json"))
}

pub fn default_state_path() -> Result<PathBuf, UpdaterError> {
    Ok(default_waylode_config_dir()?.join("updater-state.json"))
}

/// Reads a regular file refusing symlinks (`O_NOFOLLOW`) and capping length.
pub fn read_private_regular_file(path: &Path) -> Result<String, UpdaterError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| UpdaterError::ConfigIo(format!("cannot stat file: {e}")))?;
    if meta.file_type().is_symlink() {
        return Err(UpdaterError::ConfigIo(
            "refusing symlink config file".to_string(),
        ));
    }
    if !meta.file_type().is_file() {
        return Err(UpdaterError::ConfigIo(
            "config path is not a regular file".to_string(),
        ));
    }
    if meta.len() > MAX_STATE_FILE_BYTES {
        return Err(UpdaterError::ConfigIo(format!(
            "config file exceeds {MAX_STATE_FILE_BYTES} byte limit"
        )));
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(path)
        .map_err(|e| UpdaterError::ConfigIo(format!("cannot open file: {e}")))?;
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_STATE_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| UpdaterError::ConfigIo(format!("cannot read file: {e}")))?;
    if buf.len() as u64 > MAX_STATE_FILE_BYTES {
        return Err(UpdaterError::ConfigIo(
            "config file exceeded size limit while reading".to_string(),
        ));
    }
    String::from_utf8(buf)
        .map_err(|e| UpdaterError::ConfigIo(format!("config file is not valid UTF-8: {e}")))
}

/// Writes `bytes` atomically to `path` with `0600` mode and `O_NOFOLLOW`.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<(), UpdaterError> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(UpdaterError::ConfigIo(
                "refusing to overwrite symlink".to_string(),
            ));
        }
    }
    let Some(parent) = path.parent() else {
        return Err(UpdaterError::ConfigIo(
            "config path has no parent directory".to_string(),
        ));
    };
    fs::create_dir_all(parent)
        .map_err(|e| UpdaterError::ConfigIo(format!("cannot create config dir: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }

    let mut rand_suffix = [0u8; 8];
    getrandom::fill(&mut rand_suffix)
        .map_err(|e| UpdaterError::ConfigIo(format!("cannot generate temp suffix: {e}")))?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("updater");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}", hex_encode(&rand_suffix)));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }

    let mut file = opts
        .open(&tmp_path)
        .map_err(|e| UpdaterError::ConfigIo(format!("cannot create temp file: {e}")))?;
    if let Err(e) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(UpdaterError::ConfigIo(format!(
            "failed writing temp file: {e}"
        )));
    }
    drop(file);

    // Re-check destination is not a symlink before atomic rename.
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            let _ = fs::remove_file(&tmp_path);
            return Err(UpdaterError::ConfigIo(
                "refusing to replace symlink".to_string(),
            ));
        }
    }

    fs::rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        UpdaterError::ConfigIo(format!("atomic rename failed: {e}"))
    })
}

// ---------------------------------------------------------------------------
// Channel Persistence (with Legacy Read-Only Migration)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedChannelWrite {
    channel: ReleaseChannel,
}

#[derive(Debug, Clone, Deserialize)]
struct PersistedChannelRead {
    channel: String,
}

/// Reads the persisted update channel from `path`, defaulting to `Stable` when
/// absent. Maps legacy `beta`/`preview` to `Labs` during read-only migration.
pub fn load_channel_from(path: &Path) -> Result<ReleaseChannel, UpdaterError> {
    if !path.exists() && fs::symlink_metadata(path).is_err() {
        return Ok(ReleaseChannel::Stable);
    }
    let raw = read_private_regular_file(path)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(ReleaseChannel::Stable);
    }
    if let Ok(parsed) = serde_json::from_str::<PersistedChannelRead>(trimmed) {
        return ReleaseChannel::parse_migrating_legacy(&parsed.channel);
    }
    ReleaseChannel::parse_migrating_legacy(trimmed)
}

/// Persists `channel` atomically to `path` with `0600` mode and `O_NOFOLLOW`.
pub fn save_channel_to(path: &Path, channel: ReleaseChannel) -> Result<(), UpdaterError> {
    let payload = serde_json::to_string_pretty(&PersistedChannelWrite { channel })
        .map_err(|e| UpdaterError::ConfigIo(e.to_string()))?;
    write_private_atomic(path, format!("{payload}\n").as_bytes())
}

/// Loads the active channel, consulting enterprise `policy.json` before
/// `channel.json`. Fails closed if `policy.json` is rejected.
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
                return ReleaseChannel::parse_migrating_legacy(pinned);
            }
            load_channel_from(path)
        }
        PolicyLoadOutcome::Absent => load_channel_from(path),
    }
}

/// Persists `channel` to `path`, enforcing enterprise policy locks and channel
/// eligibility.
pub fn save_channel_with_policy_and_eligibility(
    path: &Path,
    channel: ReleaseChannel,
    outcome: &PolicyLoadOutcome,
    eligibility: &dyn ChannelEligibility,
) -> Result<(), UpdaterError> {
    match outcome {
        PolicyLoadOutcome::Rejected { reason, .. } => {
            return Err(UpdaterError::UpdatesDisabledByPolicy(reason.clone()));
        }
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
                let pinned = ReleaseChannel::parse_migrating_legacy(pinned_raw)?;
                return Err(UpdaterError::ChannelLockedByPolicy {
                    pinned,
                    reason: format!("pinned_channel is set in '{}'", policy_path.display()),
                });
            }
        }
        PolicyLoadOutcome::Absent => {}
    }
    eligibility.check_channel(channel)?;
    save_channel_to(path, channel)
}

pub fn load_channel() -> Result<ReleaseChannel, UpdaterError> {
    let path = default_channel_path()?;
    load_channel_with_policy(&path, &load_enterprise_policy())
}

pub fn save_channel(channel: ReleaseChannel) -> Result<(), UpdaterError> {
    save_channel_with_eligibility(channel, &CoreChannelEligibility)
}

pub fn save_channel_with_eligibility(
    channel: ReleaseChannel,
    eligibility: &dyn ChannelEligibility,
) -> Result<(), UpdaterError> {
    let path = default_channel_path()?;
    save_channel_with_policy_and_eligibility(&path, channel, &load_enterprise_policy(), eligibility)
}

pub fn channel_status() -> Result<UpdaterChannelStatus, UpdaterError> {
    let path = default_channel_path()?;
    let outcome = load_enterprise_policy();
    let (policy_locked, updates_disabled) = match &outcome {
        PolicyLoadOutcome::Rejected { .. } => (true, true),
        PolicyLoadOutcome::Loaded { policy, .. } => (
            policy.pinned_channel.is_some(),
            policy.updates_disabled == Some(true),
        ),
        PolicyLoadOutcome::Absent => (false, false),
    };
    let channel = load_channel_with_policy(&path, &outcome)?;
    Ok(UpdaterChannelStatus {
        current_version: CURRENT_VERSION.to_string(),
        channel,
        config_path: path.to_string_lossy().into_owned(),
        ptyd_preserves_terminals: true,
        policy_locked,
        updates_disabled,
    })
}

// ---------------------------------------------------------------------------
// Updater State Persistence
// ---------------------------------------------------------------------------

pub fn load_or_init_state_from(path: &Path) -> Result<UpdaterState, UpdaterError> {
    if !path.exists() && fs::symlink_metadata(path).is_err() {
        let state = UpdaterState::new_random()?;
        save_state_to(path, &state)?;
        return Ok(state);
    }
    let raw = read_private_regular_file(path)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        let state = UpdaterState::new_random()?;
        save_state_to(path, &state)?;
        return Ok(state);
    }
    serde_json::from_str::<UpdaterState>(trimmed)
        .map_err(|e| UpdaterError::ConfigIo(format!("malformed updater-state.json: {e}")))
}

pub fn save_state_to(path: &Path, state: &UpdaterState) -> Result<(), UpdaterError> {
    let payload =
        serde_json::to_string_pretty(state).map_err(|e| UpdaterError::ConfigIo(e.to_string()))?;
    write_private_atomic(path, format!("{payload}\n").as_bytes())
}

pub fn rollback_status() -> Result<UpdaterRollbackStatus, UpdaterError> {
    let path = default_state_path()?;
    let state = load_or_init_state_from(&path)?;
    Ok(UpdaterRollbackStatus {
        last_healthy_version: state.last_healthy_version,
        has_pending_update: state.pending_update.is_some(),
        pending_version: state
            .pending_update
            .as_ref()
            .map(|p| p.target_version.clone()),
        skipped_versions: state.skipped_versions,
        last_rollback: state.last_rollback,
    })
}

// ---------------------------------------------------------------------------
// Pure-Rust BLAKE2b-512 (RFC 7693) for Minisign `ED` Prehashed Signatures
// ---------------------------------------------------------------------------

const BLAKE2B_IV: [u64; 8] = [
    0x6a09e667f3bcc908,
    0xbb67ae8584caa73b,
    0x3c6ef372fe94f82b,
    0xa54ff53a5f1d36f1,
    0x510e527fade682d1,
    0x9b05688c2b3e6c1f,
    0x1f83d9abfb41bd6b,
    0x5be0cd19137e2179,
];

const BLAKE2B_SIGMA: [[usize; 16]; 10] = [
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
];

#[inline]
fn blake2b_g(v: &mut [u64; 16], a: usize, b: usize, c: usize, d: usize, x: u64, y: u64) {
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
    v[d] = (v[d] ^ v[a]).rotate_right(32);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(24);
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
    v[d] = (v[d] ^ v[a]).rotate_right(16);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(63);
}

fn blake2b_compress(h: &mut [u64; 8], block: &[u8; 128], t: u128, last: bool) {
    let mut m = [0u64; 16];
    for (i, chunk) in block.chunks_exact(8).enumerate() {
        m[i] = u64::from_le_bytes(chunk.try_into().unwrap());
    }
    let mut v = [0u64; 16];
    v[..8].copy_from_slice(h);
    v[8..].copy_from_slice(&BLAKE2B_IV);
    v[12] ^= t as u64;
    v[13] ^= (t >> 64) as u64;
    if last {
        v[14] = !v[14];
    }
    for round in 0..12 {
        let s = &BLAKE2B_SIGMA[round % 10];
        blake2b_g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
        blake2b_g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
        blake2b_g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
        blake2b_g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
        blake2b_g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
        blake2b_g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
        blake2b_g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
        blake2b_g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
    }
    for i in 0..8 {
        h[i] ^= v[i] ^ v[i + 8];
    }
}

/// Computes an unkeyed BLAKE2b-512 digest (RFC 7693) with zero external crates.
pub fn blake2b_512(input: &[u8]) -> [u8; 64] {
    let mut h = BLAKE2B_IV;
    // Parameter block XOR: digest_len = 64 (0x40), key_len = 0, fanout = 1, depth = 1.
    h[0] ^= 0x0101_0040;

    let mut offset = 0usize;
    let mut t: u128 = 0;
    while input.len().saturating_sub(offset) > 128 {
        let block: &[u8; 128] = input[offset..offset + 128].try_into().unwrap();
        t += 128;
        blake2b_compress(&mut h, block, t, false);
        offset += 128;
    }

    let rem = &input[offset..];
    let mut final_block = [0u8; 128];
    final_block[..rem.len()].copy_from_slice(rem);
    t += rem.len() as u128;
    blake2b_compress(&mut h, &final_block, t, true);

    let mut out = [0u8; 64];
    for (i, word) in h.iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(&word.to_le_bytes());
    }
    out
}

// ---------------------------------------------------------------------------
// Minisign Public Key & Signature Verifier (matches sign-updater-assets.mjs)
// ---------------------------------------------------------------------------

const TRUSTED_COMMENT_PREFIX: &str = "trusted comment: ";

/// Parsed Minisign Ed25519 public key.
#[derive(Debug, Clone)]
pub struct MinisignPublicKey {
    pub key_id: [u8; 8],
    pub verifying_key: VerifyingKey,
}

fn decode_strict_base64(input: &str, what: &str) -> Result<Vec<u8>, UpdaterError> {
    let trimmed = input.trim();
    if trimmed.is_empty()
        || trimmed.len() % 4 != 0
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=')
    {
        return Err(UpdaterError::InvalidSignature(format!(
            "{what} is not valid base64"
        )));
    }
    base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|e| UpdaterError::InvalidSignature(format!("{what} base64 decode failed: {e}")))
}

/// Parses `plugins.updater.pubkey` (base64 of a 2-line Minisign public key).
pub fn parse_minisign_pubkey(pubkey_b64: &str) -> Result<MinisignPublicKey, UpdaterError> {
    let decoded = decode_strict_base64(pubkey_b64, "updater public key")
        .map_err(|e| UpdaterError::InvalidPublicKey(e.to_string()))?;
    let text = String::from_utf8(decoded)
        .map_err(|_| UpdaterError::InvalidPublicKey("public key is not UTF-8".to_string()))?;
    let body_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("untrusted comment:"))
        .ok_or_else(|| {
            UpdaterError::InvalidPublicKey("missing public key body line".to_string())
        })?;
    let raw = decode_strict_base64(body_line, "updater public key body")
        .map_err(|e| UpdaterError::InvalidPublicKey(e.to_string()))?;
    if raw.len() != 42 || &raw[0..2] != b"Ed" {
        return Err(UpdaterError::InvalidPublicKey(
            "updater public key is not a 42-byte Minisign Ed25519 key".to_string(),
        ));
    }
    let key_id: [u8; 8] = raw[2..10].try_into().unwrap();
    let pk_bytes: [u8; 32] = raw[10..42].try_into().unwrap();
    let verifying_key = VerifyingKey::from_bytes(&pk_bytes)
        .map_err(|e| UpdaterError::InvalidPublicKey(format!("invalid Ed25519 key: {e}")))?;
    Ok(MinisignPublicKey {
        key_id,
        verifying_key,
    })
}

/// Loads and parses the embedded `plugins.updater.pubkey` from `tauri.conf.json`.
pub fn embedded_updater_pubkey() -> Result<MinisignPublicKey, UpdaterError> {
    let conf: serde_json::Value = serde_json::from_str(EMBEDDED_TAURI_CONF).map_err(|e| {
        UpdaterError::InvalidPublicKey(format!("invalid embedded tauri.conf.json: {e}"))
    })?;
    let pubkey = conf
        .get("plugins")
        .and_then(|p| p.get("updater"))
        .and_then(|u| u.get("pubkey"))
        .and_then(|k| k.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            UpdaterError::InvalidPublicKey(
                "plugins.updater.pubkey missing from tauri.conf.json".to_string(),
            )
        })?;
    parse_minisign_pubkey(pubkey)
}

/// Verifies a Minisign `.sig` payload (base64-encoded 4-line box) against
/// `pubkey`, enforcing:
/// - `key_id` match
/// - algorithm `Ed` (pure Ed25519) or `ED` (BLAKE2b-512 prehashed Ed25519)
/// - trusted comment fields `file:<expected_file>` and `version:<expected_version>`
/// - global signature over `signature || trusted_comment`
/// - when `content` is `Some(bytes)`, payload signature over `bytes` (or
///   `blake2b_512(bytes)` for `ED`).
pub fn verify_minisign_signature(
    sig_b64: &str,
    expected_file: &str,
    expected_version: &str,
    content: Option<&[u8]>,
    pubkey: &MinisignPublicKey,
) -> Result<(), UpdaterError> {
    let decoded = decode_strict_base64(sig_b64, "signature")?;
    let text = String::from_utf8(decoded)
        .map_err(|_| UpdaterError::InvalidSignature("signature box is not UTF-8".to_string()))?;
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() < 4
        || !lines[0].starts_with("untrusted comment:")
        || !lines[2].starts_with(TRUSTED_COMMENT_PREFIX)
    {
        return Err(UpdaterError::InvalidSignature(
            "signature is not a valid 4-line Minisign box".to_string(),
        ));
    }
    let body = decode_strict_base64(lines[1], "signature body")?;
    let global = decode_strict_base64(lines[3], "global signature")?;
    if body.len() != 74 || global.len() != 64 {
        return Err(UpdaterError::InvalidSignature(
            "invalid Minisign body or global signature length".to_string(),
        ));
    }
    let alg = &body[0..2];
    if alg != b"Ed" && alg != b"ED" {
        return Err(UpdaterError::InvalidSignature(
            "unsupported Minisign signature algorithm".to_string(),
        ));
    }
    if body[2..10] != pubkey.key_id {
        return Err(UpdaterError::InvalidSignature(
            "signature key id does not match trusted updater public key".to_string(),
        ));
    }

    let trusted = &lines[2][TRUSTED_COMMENT_PREFIX.len()..];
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

    let sig_bytes: [u8; 64] = body[10..74].try_into().unwrap();
    let global_bytes: [u8; 64] = global.try_into().unwrap();
    let sig = Signature::from_bytes(&sig_bytes);
    let global_sig = Signature::from_bytes(&global_bytes);

    // Always verify global signature over signature || trusted_comment.
    let mut global_msg = Vec::with_capacity(64 + trusted.len());
    global_msg.extend_from_slice(&sig_bytes);
    global_msg.extend_from_slice(trusted.as_bytes());
    pubkey
        .verifying_key
        .verify(&global_msg, &global_sig)
        .map_err(|_| {
            UpdaterError::InvalidSignature("trusted comment global signature mismatch".to_string())
        })?;

    if let Some(bytes) = content {
        if alg == b"ED" {
            let digest = blake2b_512(bytes);
            pubkey.verifying_key.verify(&digest, &sig).map_err(|_| {
                UpdaterError::InvalidSignature(
                    "prehashed Ed25519 payload signature mismatch".to_string(),
                )
            })?;
        } else {
            pubkey.verifying_key.verify(bytes, &sig).map_err(|_| {
                UpdaterError::InvalidSignature("Ed25519 payload signature mismatch".to_string())
            })?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// SemVer, URL Validation, Rollout Bucketing, & Full Manifest Verification
// ---------------------------------------------------------------------------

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
        let parse_num = |s: &str| -> Result<u64, UpdaterError> {
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return Err(UpdaterError::InvalidVersion(raw.to_string()));
            }
            s.parse::<u64>()
                .map_err(|_| UpdaterError::InvalidVersion(raw.to_string()))
        };
        let major = parse_num(parts[0])?;
        let minor = parse_num(parts[1])?;
        let patch = parse_num(parts[2])?;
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

/// Validates that `raw` is HTTPS AND pinned to either the enterprise
/// `custom_update_base_url` or the official Waylode GitHub release origin.
pub fn validate_origin_url(
    raw: &str,
    custom_base_url: Option<&str>,
    is_notes_url: bool,
) -> Result<String, UpdaterError> {
    let url = validate_https_url(raw)?;
    if let Some(expected_base) = custom_base_url {
        let normalized_base = expected_base.trim_end_matches('/');
        let matches = url == normalized_base
            || url
                .strip_prefix(normalized_base)
                .is_some_and(|rest| rest.starts_with('/'));
        if !matches {
            return Err(UpdaterError::CustomUpdateUrlMismatch {
                expected_base: expected_base.to_string(),
                actual: url,
            });
        }
        return Ok(url);
    }
    let expected_prefix = if is_notes_url {
        format!("https://github.com/{DEFAULT_RELEASE_REPO}/releases/tag/")
    } else {
        format!("https://github.com/{DEFAULT_RELEASE_REPO}/releases/download/")
    };
    if !url.starts_with(&expected_prefix) {
        return Err(UpdaterError::OffOriginUrl(format!(
            "URL must start with '{expected_prefix}'"
        )));
    }
    Ok(url)
}

/// Deterministic local staged-rollout bucket (`0..100`) computed as
/// `sha256(install_id || version) % 100` (first 8 bytes big-endian mod 100).
pub fn rollout_bucket(install_id: &str, version: &str) -> u8 {
    let mut hasher = Sha256::new();
    hasher.update(install_id.as_bytes());
    hasher.update(b":");
    hasher.update(version.as_bytes());
    let digest = hasher.finalize();
    let val = u64::from_be_bytes(digest[0..8].try_into().unwrap());
    (val % 100) as u8
}

/// Computes lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_encode(&digest)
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

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Resolves the manifest platform key (`{os}-{arch}-{installer}`) for the host.
pub fn current_platform_target_key(os: &str, arch: &str, install_method: &str) -> Option<String> {
    match (os, arch, install_method) {
        ("macos", "aarch64", "macos_app") => Some("darwin-aarch64-app".to_string()),
        ("macos", "x86_64", "macos_app") => Some("darwin-x86_64-app".to_string()),
        ("linux", "x86_64", "linux_appimage") => Some("linux-x86_64-appimage".to_string()),
        ("linux", "aarch64", "linux_appimage") => Some("linux-aarch64-appimage".to_string()),
        ("windows", "x86_64", "windows_installer") => Some("windows-x86_64-nsis".to_string()),
        ("windows", "aarch64", "windows_installer") => Some("windows-aarch64-nsis".to_string()),
        _ => None,
    }
}

/// Full cryptographic and policy verification of a channel manifest JSON.
#[allow(clippy::too_many_arguments)]
pub fn verify_channel_manifest(
    manifest_json: &str,
    current_version: &str,
    subscribed_channel: ReleaseChannel,
    target_key: &str,
    pubkey: &MinisignPublicKey,
    policy_outcome: &PolicyLoadOutcome,
    state: &UpdaterState,
    manual: bool,
    eligibility: &dyn ChannelEligibility,
) -> Result<VerifiedManifestUpdate, UpdaterError> {
    let mut effective_channel = subscribed_channel;
    let mut custom_base_url: Option<&str> = None;

    match policy_outcome {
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
                effective_channel = ReleaseChannel::parse_migrating_legacy(pinned_raw)?;
            }
            if let Some(ref base) = policy.custom_update_base_url {
                custom_base_url = Some(base.as_str());
            }
        }
        PolicyLoadOutcome::Absent => {}
    }

    eligibility.check_channel(effective_channel)?;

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

    if !effective_channel.accepts(manifest.waylode.channel) {
        return Err(UpdaterError::ChannelMismatch {
            subscribed: effective_channel,
            manifest: manifest.waylode.channel,
        });
    }

    // Strict SemVer anti-downgrade: reject <= current_version AND <= last_healthy_version.
    let current_sv = SemVer::parse(current_version)?;
    let candidate_sv = SemVer::parse(&manifest.version)?;
    if candidate_sv <= current_sv {
        return Err(UpdaterError::DowngradeRefused {
            current: current_version.to_string(),
            candidate: manifest.version.clone(),
        });
    }
    if let Some(ref healthy) = state.last_healthy_version {
        let healthy_sv = SemVer::parse(healthy)?;
        if candidate_sv <= healthy_sv {
            return Err(UpdaterError::DowngradeRefused {
                current: healthy.clone(),
                candidate: manifest.version.clone(),
            });
        }
    }

    // Verify signed waylode.meta and waylode.meta_sig BEFORE trusting any metadata.
    let meta_bytes = decode_strict_base64(&manifest.waylode.meta, "waylode.meta")?;
    let meta_file = format!("Waylode_{}_update-meta.json", manifest.version.trim());
    verify_minisign_signature(
        &manifest.waylode.meta_sig,
        &meta_file,
        manifest.version.trim(),
        Some(&meta_bytes),
        pubkey,
    )?;

    let meta: SignedUpdateMeta = serde_json::from_slice(&meta_bytes)
        .map_err(|e| UpdaterError::InvalidManifestJson(format!("invalid waylode.meta: {e}")))?;

    if meta.schema != WAYLODE_MANIFEST_SCHEMA {
        return Err(UpdaterError::InvalidManifestJson(format!(
            "unsupported waylode.meta schema {}",
            meta.schema
        )));
    }
    if meta.version.trim() != manifest.version.trim() {
        return Err(UpdaterError::InvalidSignature(
            "waylode.meta version does not match manifest version".to_string(),
        ));
    }
    // Channel-confusion protection: signed meta must authorize the subscribed channel.
    if !meta.channels.contains(&effective_channel) {
        return Err(UpdaterError::ChannelMismatch {
            subscribed: effective_channel,
            manifest: manifest.waylode.channel,
        });
    }
    if sha256_hex(manifest.notes.as_bytes()) != meta.notes_sha256.trim().to_ascii_lowercase() {
        return Err(UpdaterError::InvalidSignature(
            "manifest notes SHA-256 does not match signed waylode.meta.notes_sha256".to_string(),
        ));
    }

    let notes_url = validate_origin_url(&manifest.waylode.notes_url, custom_base_url, true)?;

    // Check skip list, halt, and staged rollout (suppressed on automatic checks).
    if !manual {
        if state
            .skipped_versions
            .iter()
            .any(|v| v == manifest.version.trim())
        {
            return Err(UpdaterError::VersionSkipped(manifest.version.clone()));
        }
        if manifest.waylode.halted {
            return Err(UpdaterError::ReleaseHalted(
                manifest.waylode.halt_reason.clone(),
            ));
        }
        let bucket = rollout_bucket(&state.install_id, manifest.version.trim());
        if bucket >= manifest.waylode.rollout.percent {
            return Err(UpdaterError::RolloutDeferred {
                bucket,
                percent: manifest.waylode.rollout.percent,
            });
        }
    }

    let platform_entry = manifest
        .platforms
        .get(target_key)
        .ok_or_else(|| UpdaterError::TargetNotFound(target_key.to_string()))?;
    let signed_platform = meta
        .platforms
        .get(target_key)
        .ok_or_else(|| UpdaterError::TargetNotFound(target_key.to_string()))?;

    let sha256 = signed_platform.sha256.trim().to_ascii_lowercase();
    if !is_valid_sha256_hex(&sha256) {
        return Err(UpdaterError::InvalidSha256(signed_platform.sha256.clone()));
    }
    let url = validate_origin_url(&platform_entry.url, custom_base_url, false)?;

    // Authenticate the platform signature box (key_id, file:<name>, version:<v>, global sig).
    verify_minisign_signature(
        &platform_entry.signature,
        &signed_platform.file,
        manifest.version.trim(),
        None,
        pubkey,
    )?;

    // Validate optional deltas for this target.
    let mut verified_deltas = Vec::new();
    if let Some(raw_deltas) = meta.deltas.get(target_key) {
        for delta in raw_deltas {
            if !is_valid_sha256_hex(&delta.from_sha256)
                || !is_valid_sha256_hex(&delta.to_sha256)
                || !is_valid_sha256_hex(&delta.delta_sha256)
                || delta.to_sha256.to_ascii_lowercase() != sha256
            {
                continue;
            }
            if validate_origin_url(&delta.url, custom_base_url, false).is_err() {
                continue;
            }
            if verify_minisign_signature(
                &delta.signature,
                &delta.file,
                manifest.version.trim(),
                None,
                pubkey,
            )
            .is_ok()
            {
                verified_deltas.push(delta.clone());
            }
        }
    }

    Ok(VerifiedManifestUpdate {
        version: manifest.version.trim().to_string(),
        channel: manifest.waylode.channel,
        target: target_key.to_string(),
        file: signed_platform.file.clone(),
        sha256,
        url,
        signature: platform_entry.signature.trim().to_string(),
        notes: manifest.notes,
        notes_url,
        critical: meta.critical,
        min_supported: meta.min_supported,
        signature_verified: true,
        deltas: verified_deltas,
    })
}

// ---------------------------------------------------------------------------
// Zero-Dependency Signed Binary Delta (`WLDP1`) + Full-Payload Fallback
// ---------------------------------------------------------------------------

/// Encodes a deterministic `WLDP1` binary delta from `base` to `target`.
/// Format:
/// - 5 bytes magic: `b"WLDP1"`
/// - 8 bytes little-endian u64: expected target length
/// - stream of opcodes:
///   - `0x01` + u64 offset + u64 len: copy `len` bytes from `base[offset..offset+len]`
///   - `0x02` + u64 len + `len` literal bytes
pub fn encode_delta(base: &[u8], target: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(DELTA_MAGIC);
    out.extend_from_slice(&(target.len() as u64).to_le_bytes());

    let prefix_len = base
        .iter()
        .zip(target.iter())
        .take_while(|(a, b)| a == b)
        .count();
    if prefix_len > 0 {
        out.push(0x01);
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&(prefix_len as u64).to_le_bytes());
    }
    let rem = &target[prefix_len..];
    if !rem.is_empty() {
        out.push(0x02);
        out.extend_from_slice(&(rem.len() as u64).to_le_bytes());
        out.extend_from_slice(rem);
    }
    out
}

/// Applies a `WLDP1` binary delta to `base`, enforcing strict bounds.
pub fn apply_delta(
    base: &[u8],
    delta: &[u8],
    max_output_bytes: usize,
) -> Result<Vec<u8>, UpdaterError> {
    if delta.len() < 13 || &delta[0..5] != DELTA_MAGIC {
        return Err(UpdaterError::DeltaFailed(
            "invalid delta magic header".to_string(),
        ));
    }
    let expected_len = u64::from_le_bytes(delta[5..13].try_into().unwrap()) as usize;
    if expected_len > max_output_bytes {
        return Err(UpdaterError::DeltaFailed(
            "delta target size exceeds safety cap".to_string(),
        ));
    }
    let mut out = Vec::with_capacity(expected_len);
    let mut pos = 13usize;
    while pos < delta.len() {
        let op = delta[pos];
        pos += 1;
        match op {
            0x01 => {
                if pos + 16 > delta.len() {
                    return Err(UpdaterError::DeltaFailed(
                        "truncated copy instruction".to_string(),
                    ));
                }
                let offset = u64::from_le_bytes(delta[pos..pos + 8].try_into().unwrap()) as usize;
                let len = u64::from_le_bytes(delta[pos + 8..pos + 16].try_into().unwrap()) as usize;
                pos += 16;
                let end = offset
                    .checked_add(len)
                    .ok_or_else(|| UpdaterError::DeltaFailed("copy range overflow".to_string()))?;
                if end > base.len() || out.len().saturating_add(len) > expected_len {
                    return Err(UpdaterError::DeltaFailed(
                        "copy range out of bounds".to_string(),
                    ));
                }
                out.extend_from_slice(&base[offset..end]);
            }
            0x02 => {
                if pos + 8 > delta.len() {
                    return Err(UpdaterError::DeltaFailed(
                        "truncated literal instruction".to_string(),
                    ));
                }
                let len = u64::from_le_bytes(delta[pos..pos + 8].try_into().unwrap()) as usize;
                pos += 8;
                let end = pos.checked_add(len).ok_or_else(|| {
                    UpdaterError::DeltaFailed("literal range overflow".to_string())
                })?;
                if end > delta.len() || out.len().saturating_add(len) > expected_len {
                    return Err(UpdaterError::DeltaFailed(
                        "literal range out of bounds".to_string(),
                    ));
                }
                out.extend_from_slice(&delta[pos..end]);
                pos = end;
            }
            _ => {
                return Err(UpdaterError::DeltaFailed(format!(
                    "unknown delta opcode 0x{op:02x}"
                )));
            }
        }
    }
    if out.len() != expected_len {
        return Err(UpdaterError::DeltaFailed(
            "delta output length mismatch".to_string(),
        ));
    }
    Ok(out)
}

/// Resolves verified target payload bytes, trying a matching signed binary delta
/// first and falling back cleanly to the full signed payload if no delta matches
/// or if delta download/signature/patch/hash verification fails.
pub fn resolve_payload_with_delta_fallback<FD, FF>(
    update: &VerifiedManifestUpdate,
    current_base_bytes: Option<&[u8]>,
    pubkey: &MinisignPublicKey,
    mut fetch_delta: FD,
    mut fetch_full: FF,
) -> Result<(Vec<u8>, bool), UpdaterError>
where
    FD: FnMut(&SignedDeltaEntry) -> Result<Vec<u8>, UpdaterError>,
    FF: FnMut(&str) -> Result<Vec<u8>, UpdaterError>,
{
    if let Some(base) = current_base_bytes {
        let base_sha = sha256_hex(base);
        if let Some(delta_entry) = update
            .deltas
            .iter()
            .find(|d| d.from_sha256.eq_ignore_ascii_case(&base_sha))
        {
            if let Ok(delta_bytes) = fetch_delta(delta_entry) {
                let delta_ok = sha256_hex(&delta_bytes)
                    .eq_ignore_ascii_case(&delta_entry.delta_sha256)
                    && verify_minisign_signature(
                        &delta_entry.signature,
                        &delta_entry.file,
                        &update.version,
                        Some(&delta_bytes),
                        pubkey,
                    )
                    .is_ok();
                if delta_ok {
                    if let Ok(patched) = apply_delta(base, &delta_bytes, MAX_PAYLOAD_BYTES as usize)
                    {
                        if sha256_hex(&patched).eq_ignore_ascii_case(&update.sha256)
                            && verify_minisign_signature(
                                &update.signature,
                                &update.file,
                                &update.version,
                                Some(&patched),
                                pubkey,
                            )
                            .is_ok()
                        {
                            return Ok((patched, true));
                        }
                    }
                }
            }
            log::warn!(
                target: "updater",
                "signed binary delta failed verification or patching; falling back to full payload"
            );
        }
    }

    let full_bytes = fetch_full(&update.url)?;
    let actual_sha = sha256_hex(&full_bytes);
    if !actual_sha.eq_ignore_ascii_case(&update.sha256) {
        return Err(UpdaterError::InvalidSha256(format!(
            "downloaded payload SHA-256 mismatch: expected {}, got {actual_sha}",
            update.sha256
        )));
    }
    verify_minisign_signature(
        &update.signature,
        &update.file,
        &update.version,
        Some(&full_bytes),
        pubkey,
    )?;
    Ok((full_bytes, false))
}

// ---------------------------------------------------------------------------
// HTTPS Client & Streaming Download (existing reqwest + rustls-no-provider)
// ---------------------------------------------------------------------------

/// Builds the updater's rustls-backed `reqwest::Client` using the existing
/// ring-based OS-root TLS configuration (`relay_tls_client_config`).
/// Sends zero user identifiers, cookies, or auth headers.
pub fn build_updater_http_client(timeout: Duration) -> Result<reqwest::Client, UpdaterError> {
    let tls = crate::remote::tunnel::relay_tls_client_config()
        .map_err(|e| UpdaterError::Network(format!("TLS setup failed: {e}")))?;
    reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::limited(5))
        .timeout(timeout)
        .connect_timeout(UPDATER_CONNECT_TIMEOUT)
        .user_agent(concat!("Waylode/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| UpdaterError::Network(format!("HTTP client build failed: {e}")))
}

/// Fetches the channel manifest JSON over HTTPS. Treats HTTP 404 as `Ok(None)`
/// ("no update", per `docs/RELEASE_CHANNELS.md`).
pub async fn fetch_channel_manifest_async(url: &str) -> Result<Option<String>, UpdaterError> {
    let valid_url = validate_https_url(url)?;
    let client = build_updater_http_client(MANIFEST_REQUEST_TIMEOUT)?;
    let response = client
        .get(&valid_url)
        .send()
        .await
        .map_err(|e| UpdaterError::Network(format!("manifest request failed: {e}")))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(UpdaterError::Network(format!(
            "manifest request returned HTTP {}",
            response.status().as_u16()
        )));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| UpdaterError::Network(format!("manifest body read failed: {e}")))?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(UpdaterError::InvalidManifestJson(
            "manifest exceeds maximum allowed size".to_string(),
        ));
    }
    let text = String::from_utf8(bytes.to_vec())
        .map_err(|_| UpdaterError::InvalidManifestJson("manifest is not UTF-8".to_string()))?;
    Ok(Some(text))
}

/// Downloads an HTTPS payload while streaming its SHA-256 digest and verifies
/// both SHA-256 and Minisign signature before committing to `dest_path`.
pub async fn download_and_verify_payload_async(
    url: &str,
    expected_sha256: &str,
    expected_file: &str,
    expected_version: &str,
    signature: &str,
    pubkey: &MinisignPublicKey,
    dest_path: &Path,
) -> Result<(), UpdaterError> {
    let valid_url = validate_https_url(url)?;
    let client = build_updater_http_client(DOWNLOAD_REQUEST_TIMEOUT)?;
    let mut response = client
        .get(&valid_url)
        .send()
        .await
        .map_err(|e| UpdaterError::Network(format!("payload download failed: {e}")))?;
    if !response.status().is_success() {
        return Err(UpdaterError::Network(format!(
            "payload download returned HTTP {}",
            response.status().as_u16()
        )));
    }

    let mut hasher = Sha256::new();
    let mut buf = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| UpdaterError::Network(format!("payload stream error: {e}")))?
    {
        if (buf.len() as u64).saturating_add(chunk.len() as u64) > MAX_PAYLOAD_BYTES {
            return Err(UpdaterError::Network(
                "downloaded payload exceeds maximum allowed size".to_string(),
            ));
        }
        hasher.update(&chunk);
        buf.extend_from_slice(&chunk);
    }

    let actual_sha = hex_encode(&hasher.finalize());
    if !actual_sha.eq_ignore_ascii_case(expected_sha256) {
        return Err(UpdaterError::InvalidSha256(format!(
            "streaming SHA-256 mismatch: expected {expected_sha256}, got {actual_sha}"
        )));
    }
    verify_minisign_signature(
        signature,
        expected_file,
        expected_version,
        Some(&buf),
        pubkey,
    )?;
    write_private_atomic(dest_path, &buf)
}

// ---------------------------------------------------------------------------
// Safe Pure-Rust TAR Extraction (Rejects Path Traversal & Symlink Escapes)
// ---------------------------------------------------------------------------

/// Validates a relative archive entry path against traversal, absolute paths,
/// Windows drive prefixes, and NUL bytes.
pub fn validate_archive_entry_path(raw: &str) -> Result<PathBuf, UpdaterError> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(UpdaterError::ArchiveSafety(
            "archive entry has empty or NUL path".to_string(),
        ));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(UpdaterError::ArchiveSafety(format!(
            "archive entry has absolute path '{raw}'"
        )));
    }
    let normalized = raw.replace('\\', "/");
    let mut clean = PathBuf::new();
    for component in Path::new(&normalized).components() {
        match component {
            Component::Normal(part) => {
                let s = part.to_string_lossy();
                if s.contains(':') {
                    return Err(UpdaterError::ArchiveSafety(format!(
                        "archive entry contains drive prefix '{raw}'"
                    )));
                }
                clean.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(UpdaterError::ArchiveSafety(format!(
                    "archive entry attempts path traversal '{raw}'"
                )));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(UpdaterError::ArchiveSafety(
            "archive entry resolves to empty path".to_string(),
        ));
    }
    Ok(clean)
}

fn parse_tar_octal(field: &[u8]) -> Result<u64, UpdaterError> {
    let trimmed = field
        .split(|&b| b == 0)
        .next()
        .unwrap_or(&[])
        .iter()
        .copied()
        .skip_while(|b| *b == b' ')
        .take_while(|b| *b != b' ')
        .collect::<Vec<u8>>();
    if trimmed.is_empty() {
        return Ok(0);
    }
    let s = std::str::from_utf8(&trimmed)
        .map_err(|_| UpdaterError::ArchiveSafety("non-UTF8 tar octal field".to_string()))?;
    u64::from_str_radix(s, 8)
        .map_err(|_| UpdaterError::ArchiveSafety(format!("invalid tar octal value '{s}'")))
}

fn parse_tar_str(field: &[u8]) -> Result<String, UpdaterError> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8(field[..end].to_vec())
        .map_err(|_| UpdaterError::ArchiveSafety("non-UTF8 tar string field".to_string()))
}

/// Extracts an uncompressed ustar `.tar` buffer into `dest_dir`, rejecting
/// path traversal, hardlinks, escaping symlinks, and oversized payloads.
pub fn extract_tar_safely(
    tar_bytes: &[u8],
    dest_dir: &Path,
    max_total_bytes: u64,
) -> Result<(), UpdaterError> {
    fs::create_dir_all(dest_dir)
        .map_err(|e| UpdaterError::ArchiveSafety(format!("cannot create staging dir: {e}")))?;

    let mut pos = 0usize;
    let mut total_bytes = 0u64;
    let mut entries = 0usize;

    while pos + 512 <= tar_bytes.len() {
        let header = &tar_bytes[pos..pos + 512];
        pos += 512;
        if header.iter().all(|&b| b == 0) {
            break;
        }
        entries += 1;
        if entries > MAX_TAR_ENTRIES {
            return Err(UpdaterError::ArchiveSafety(
                "archive exceeds maximum entry count".to_string(),
            ));
        }

        let name = parse_tar_str(&header[0..100])?;
        let prefix = parse_tar_str(&header[345..500])?;
        let full_name = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let mode = parse_tar_octal(&header[100..108])? as u32;
        let size = parse_tar_octal(&header[124..136])?;
        let typeflag = header[156];
        let linkname = parse_tar_str(&header[157..257])?;

        let data_blocks = size.div_ceil(512) * 512;
        let data_end = pos
            .checked_add(size as usize)
            .ok_or_else(|| UpdaterError::ArchiveSafety("tar entry size overflow".to_string()))?;
        let next_pos = pos
            .checked_add(data_blocks as usize)
            .ok_or_else(|| UpdaterError::ArchiveSafety("tar block offset overflow".to_string()))?;
        if data_end > tar_bytes.len() || next_pos > tar_bytes.len() {
            return Err(UpdaterError::ArchiveSafety(
                "truncated tar archive entry".to_string(),
            ));
        }

        // Skip PAX extended header blocks after advancing past their payload.
        if typeflag == b'x' || typeflag == b'g' {
            pos = next_pos;
            continue;
        }

        let rel_path = validate_archive_entry_path(&full_name)?;
        let out_path = dest_dir.join(&rel_path);

        match typeflag {
            b'5' => {
                fs::create_dir_all(&out_path).map_err(|e| {
                    UpdaterError::ArchiveSafety(format!("cannot create archive dir: {e}"))
                })?;
            }
            b'0' | 0 => {
                total_bytes = total_bytes.saturating_add(size);
                if total_bytes > max_total_bytes {
                    return Err(UpdaterError::ArchiveSafety(
                        "archive exceeds maximum extracted size".to_string(),
                    ));
                }
                if let Some(parent) = out_path.parent() {
                    fs::create_dir_all(parent).map_err(|e| {
                        UpdaterError::ArchiveSafety(format!("cannot create parent dir: {e}"))
                    })?;
                }
                let mut opts = OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(mode & 0o777).custom_flags(libc::O_NOFOLLOW);
                }
                let mut file = opts.open(&out_path).map_err(|e| {
                    UpdaterError::ArchiveSafety(format!("cannot write archive entry: {e}"))
                })?;
                file.write_all(&tar_bytes[pos..data_end]).map_err(|e| {
                    UpdaterError::ArchiveSafety(format!("failed writing archive entry: {e}"))
                })?;
            }
            b'2' => {
                // Relative symlinks are allowed only if they stay strictly within dest_dir.
                if linkname.starts_with('/') || linkname.starts_with('\\') {
                    return Err(UpdaterError::ArchiveSafety(format!(
                        "absolute symlink target '{linkname}' refused"
                    )));
                }
                let parent_rel = rel_path.parent().unwrap_or_else(|| Path::new(""));
                let mut depth: isize = parent_rel.components().count() as isize;
                for comp in Path::new(&linkname).components() {
                    match comp {
                        Component::ParentDir => {
                            depth -= 1;
                            if depth < 0 {
                                return Err(UpdaterError::ArchiveSafety(format!(
                                    "symlink '{full_name}' -> '{linkname}' escapes staging root"
                                )));
                            }
                        }
                        Component::Normal(_) => depth += 1,
                        Component::CurDir => {}
                        Component::RootDir | Component::Prefix(_) => {
                            return Err(UpdaterError::ArchiveSafety(format!(
                                "symlink '{linkname}' escapes staging root"
                            )));
                        }
                    }
                }
                #[cfg(unix)]
                {
                    if let Some(parent) = out_path.parent() {
                        fs::create_dir_all(parent).map_err(|e| {
                            UpdaterError::ArchiveSafety(format!(
                                "cannot create symlink parent: {e}"
                            ))
                        })?;
                    }
                    std::os::unix::fs::symlink(&linkname, &out_path).map_err(|e| {
                        UpdaterError::ArchiveSafety(format!("cannot create symlink: {e}"))
                    })?;
                }
            }
            b'1' => {
                return Err(UpdaterError::ArchiveSafety(
                    "hardlink entries are refused in update archives".to_string(),
                ));
            }
            other => {
                return Err(UpdaterError::ArchiveSafety(format!(
                    "unsupported tar entry type 0x{other:02x}"
                )));
            }
        }
        pos = next_pos;
    }

    Ok(())
}

/// Safely decompresses a `.tar.gz` archive (validating gzip header) and
/// extracts it via [`extract_tar_safely`], never invoking `sudo`.
pub fn extract_tar_gz_safely(tar_gz_path: &Path, dest_dir: &Path) -> Result<(), UpdaterError> {
    let mut header = [0u8; 2];
    let mut f = fs::File::open(tar_gz_path)
        .map_err(|e| UpdaterError::ArchiveSafety(format!("cannot open archive: {e}")))?;
    f.read_exact(&mut header)
        .map_err(|e| UpdaterError::ArchiveSafety(format!("cannot read archive header: {e}")))?;
    if header != [0x1f, 0x8b] {
        return Err(UpdaterError::ArchiveSafety(
            "archive does not have a valid gzip header".to_string(),
        ));
    }
    let output = Command::new("gzip")
        .arg("-dc")
        .arg(tar_gz_path)
        .output()
        .map_err(|e| UpdaterError::ArchiveSafety(format!("gzip decompression failed: {e}")))?;
    if !output.status.success() {
        return Err(UpdaterError::ArchiveSafety(
            "gzip decompression exited non-zero".to_string(),
        ));
    }
    extract_tar_safely(&output.stdout, dest_dir, MAX_EXTRACTED_BYTES)
}

// ---------------------------------------------------------------------------
// Platform-Specific Atomic Apply (macOS, Linux AppImage, Windows NSIS/MSI)
// ---------------------------------------------------------------------------

/// Atomically swaps a macOS `.app` bundle, retaining `<target_app>.prev` for
/// automatic rollback. Refuses symlinks and never invokes `sudo`.
pub fn apply_macos_bundle_swap(
    staged_app: &Path,
    target_app: &Path,
) -> Result<PathBuf, UpdaterError> {
    let staged_meta = fs::symlink_metadata(staged_app)
        .map_err(|e| UpdaterError::ApplyFailed(format!("staged app missing: {e}")))?;
    if staged_meta.file_type().is_symlink() || !staged_meta.is_dir() {
        return Err(UpdaterError::ApplyFailed(
            "staged macOS bundle must be a real directory".to_string(),
        ));
    }
    let target_meta = fs::symlink_metadata(target_app)
        .map_err(|e| UpdaterError::ApplyFailed(format!("installed app missing: {e}")))?;
    if target_meta.file_type().is_symlink() || !target_meta.is_dir() {
        return Err(UpdaterError::ApplyFailed(
            "refusing to replace symlinked or non-directory macOS bundle".to_string(),
        ));
    }

    let backup_path = PathBuf::from(format!("{}.prev", target_app.display()));
    if fs::symlink_metadata(&backup_path).is_ok() {
        fs::remove_dir_all(&backup_path)
            .map_err(|e| UpdaterError::ApplyFailed(format!("cannot clear old backup: {e}")))?;
    }

    fs::rename(target_app, &backup_path)
        .map_err(|e| UpdaterError::ApplyFailed(format!("cannot back up current bundle: {e}")))?;
    if let Err(e) = fs::rename(staged_app, target_app) {
        // Best-effort immediate restore on swap failure.
        let _ = fs::rename(&backup_path, target_app);
        return Err(UpdaterError::ApplyFailed(format!(
            "cannot move staged bundle into place: {e}"
        )));
    }
    Ok(backup_path)
}

/// Atomically swaps a Linux AppImage: sets `0755`, backs up current AppImage
/// to `.prev`, and renames staged AppImage into place. Refuses symlinks.
pub fn apply_linux_appimage_swap(
    staged_appimage: &Path,
    current_appimage: &Path,
) -> Result<PathBuf, UpdaterError> {
    let staged_meta = fs::symlink_metadata(staged_appimage)
        .map_err(|e| UpdaterError::ApplyFailed(format!("staged AppImage missing: {e}")))?;
    if staged_meta.file_type().is_symlink() || !staged_meta.is_file() {
        return Err(UpdaterError::ApplyFailed(
            "staged AppImage must be a regular file".to_string(),
        ));
    }
    let cur_meta = fs::symlink_metadata(current_appimage)
        .map_err(|e| UpdaterError::ApplyFailed(format!("current AppImage missing: {e}")))?;
    if cur_meta.file_type().is_symlink() || !cur_meta.is_file() {
        return Err(UpdaterError::ApplyFailed(
            "refusing to replace symlinked AppImage".to_string(),
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(staged_appimage, fs::Permissions::from_mode(0o755))
            .map_err(|e| UpdaterError::ApplyFailed(format!("chmod +x failed: {e}")))?;
    }

    let backup_path = PathBuf::from(format!("{}.prev", current_appimage.display()));
    if let Ok(meta) = fs::symlink_metadata(&backup_path) {
        if meta.file_type().is_symlink() {
            return Err(UpdaterError::ApplyFailed(
                "refusing symlinked backup AppImage path".to_string(),
            ));
        }
        let _ = fs::remove_file(&backup_path);
    }
    fs::copy(current_appimage, &backup_path)
        .map_err(|e| UpdaterError::ApplyFailed(format!("cannot back up current AppImage: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&backup_path, fs::Permissions::from_mode(0o755));
    }
    fs::rename(staged_appimage, current_appimage).map_err(|e| {
        UpdaterError::ApplyFailed(format!("cannot atomically replace AppImage: {e}"))
    })?;
    Ok(backup_path)
}

/// Prepared silent upgrade handoff for Windows NSIS/MSI installers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsHandoffPlan {
    pub program: String,
    pub args: Vec<String>,
    pub previous_installer: Option<PathBuf>,
}

/// Validates a verified Windows installer (`.exe` NSIS or `.msi` WiX) and
/// builds its silent upgrade invocation without invoking elevation shells.
pub fn prepare_windows_installer_handoff(
    verified_installer: &Path,
    previous_installer: Option<&Path>,
) -> Result<WindowsHandoffPlan, UpdaterError> {
    let meta = fs::symlink_metadata(verified_installer)
        .map_err(|e| UpdaterError::ApplyFailed(format!("verified installer missing: {e}")))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(UpdaterError::ApplyFailed(
            "verified Windows installer must be a regular file".to_string(),
        ));
    }
    let ext = verified_installer
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let path_str = verified_installer.to_string_lossy().into_owned();
    match ext.as_str() {
        "exe" => Ok(WindowsHandoffPlan {
            program: path_str,
            args: vec!["/S".to_string()],
            previous_installer: previous_installer.map(Path::to_path_buf),
        }),
        "msi" => Ok(WindowsHandoffPlan {
            program: "msiexec.exe".to_string(),
            args: vec![
                "/i".to_string(),
                path_str,
                "/qn".to_string(),
                "/norestart".to_string(),
            ],
            previous_installer: previous_installer.map(Path::to_path_buf),
        }),
        _ => Err(UpdaterError::ApplyFailed(
            "unsupported Windows installer extension (expected .exe or .msi)".to_string(),
        )),
    }
}

// ---------------------------------------------------------------------------
// Launch-Health & Automatic Rollback Supervisor
// ---------------------------------------------------------------------------

fn unix_secs_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Atomically restores `backup_path` over `installed_path` (supporting both
/// directory `.app` bundles and regular AppImage files), refusing symlinks.
pub fn restore_backup_atomically(
    installed_path: &Path,
    backup_path: &Path,
) -> Result<(), UpdaterError> {
    let backup_meta = fs::symlink_metadata(backup_path)
        .map_err(|e| UpdaterError::RollbackFailed(format!("backup bundle missing: {e}")))?;
    if backup_meta.file_type().is_symlink() {
        return Err(UpdaterError::RollbackFailed(
            "refusing symlinked backup bundle".to_string(),
        ));
    }
    if let Ok(inst_meta) = fs::symlink_metadata(installed_path) {
        if inst_meta.file_type().is_symlink() {
            return Err(UpdaterError::RollbackFailed(
                "refusing symlinked installed path".to_string(),
            ));
        }
        let failed_tmp = PathBuf::from(format!("{}.failed", installed_path.display()));
        if fs::symlink_metadata(&failed_tmp).is_ok() {
            if failed_tmp.is_dir() {
                let _ = fs::remove_dir_all(&failed_tmp);
            } else {
                let _ = fs::remove_file(&failed_tmp);
            }
        }
        fs::rename(installed_path, &failed_tmp).map_err(|e| {
            UpdaterError::RollbackFailed(format!("cannot move failed bundle aside: {e}"))
        })?;
        if let Err(e) = fs::rename(backup_path, installed_path) {
            let _ = fs::rename(&failed_tmp, installed_path);
            return Err(UpdaterError::RollbackFailed(format!(
                "cannot restore backup bundle: {e}"
            )));
        }
        if failed_tmp.is_dir() {
            let _ = fs::remove_dir_all(&failed_tmp);
        } else {
            let _ = fs::remove_file(&failed_tmp);
        }
    } else {
        fs::rename(backup_path, installed_path).map_err(|e| {
            UpdaterError::RollbackFailed(format!("cannot restore backup bundle: {e}"))
        })?;
    }
    Ok(())
}

/// Records a new launch attempt for a pending update. If the previous launch
/// never confirmed health, increments `failed_launches`; once
/// `failed_launches >= MAX_FAILED_LAUNCHES_BEFORE_ROLLBACK` (2), restores the
/// previous bundle atomically, adds the broken version to `skipped_versions`,
/// records `last_rollback`, and clears `pending_update`.
pub fn begin_launch_and_supervise(
    state_path: &Path,
) -> Result<LaunchSupervisionOutcome, UpdaterError> {
    let mut state = load_or_init_state_from(state_path)?;
    let Some(mut pending) = state.pending_update.clone() else {
        return Ok(LaunchSupervisionOutcome::NoPendingUpdate);
    };

    if pending.launch_in_progress {
        pending.failed_launches = pending.failed_launches.saturating_add(1);
    }

    if pending.failed_launches >= MAX_FAILED_LAUNCHES_BEFORE_ROLLBACK {
        let notice = execute_rollback(&mut state, &pending, unix_secs_now())?;
        save_state_to(state_path, &state)?;
        return Ok(LaunchSupervisionOutcome::RolledBack(notice));
    }

    pending.launch_in_progress = true;
    pending.launch_attempts = pending.launch_attempts.saturating_add(1);
    pending.main_ready_at_epoch_secs = None;
    let outcome = LaunchSupervisionOutcome::PendingVerification {
        target_version: pending.target_version.clone(),
        launch_attempts: pending.launch_attempts,
        failed_launches: pending.failed_launches,
    };
    state.pending_update = Some(pending);
    save_state_to(state_path, &state)?;
    Ok(outcome)
}

/// Explicitly records a failed launch before `cmd_main_ready` (for crash
/// supervisors or tests) and triggers automatic rollback after 2 failures.
pub fn record_failed_launch_and_maybe_rollback(
    state_path: &Path,
    now_epoch_secs: u64,
) -> Result<LaunchSupervisionOutcome, UpdaterError> {
    let mut state = load_or_init_state_from(state_path)?;
    let Some(mut pending) = state.pending_update.clone() else {
        return Ok(LaunchSupervisionOutcome::NoPendingUpdate);
    };
    pending.failed_launches = pending.failed_launches.saturating_add(1);
    pending.launch_in_progress = false;
    pending.main_ready_at_epoch_secs = None;

    if pending.failed_launches >= MAX_FAILED_LAUNCHES_BEFORE_ROLLBACK {
        let notice = execute_rollback(&mut state, &pending, now_epoch_secs)?;
        save_state_to(state_path, &state)?;
        return Ok(LaunchSupervisionOutcome::RolledBack(notice));
    }

    let outcome = LaunchSupervisionOutcome::PendingVerification {
        target_version: pending.target_version.clone(),
        launch_attempts: pending.launch_attempts,
        failed_launches: pending.failed_launches,
    };
    state.pending_update = Some(pending);
    save_state_to(state_path, &state)?;
    Ok(outcome)
}

fn execute_rollback(
    state: &mut UpdaterState,
    pending: &PendingUpdate,
    now_epoch_secs: u64,
) -> Result<RollbackNotice, UpdaterError> {
    restore_backup_atomically(
        Path::new(&pending.installed_path),
        Path::new(&pending.backup_path),
    )?;
    if !state
        .skipped_versions
        .iter()
        .any(|v| v == &pending.target_version)
    {
        state.skipped_versions.push(pending.target_version.clone());
    }
    let notice = RollbackNotice {
        failed_version: pending.target_version.clone(),
        restored_version: pending.previous_version.clone(),
        failed_launches: pending.failed_launches,
        rolled_back_at_epoch_secs: now_epoch_secs,
        reason: format!(
            "Waylode {} failed to start {} consecutive times before reaching ready state; restored {}.",
            pending.target_version, pending.failed_launches, pending.previous_version
        ),
    };
    state.last_rollback = Some(notice.clone());
    state.pending_update = None;
    Ok(notice)
}

/// Records that `cmd_main_ready` completed for a pending update. Does NOT mark
/// the update healthy yet — the stability window must elapse first.
pub fn mark_main_ready_in(state_path: &Path, now_epoch_secs: u64) -> Result<bool, UpdaterError> {
    let mut state = load_or_init_state_from(state_path)?;
    let Some(ref mut pending) = state.pending_update else {
        return Ok(false);
    };
    if pending.main_ready_at_epoch_secs.is_none() {
        pending.main_ready_at_epoch_secs = Some(now_epoch_secs);
        save_state_to(state_path, &state)?;
    }
    Ok(true)
}

/// Confirms launch health ONLY if `cmd_main_ready` has completed AND the
/// process has remained healthy for at least `stability_window_secs` (15 s).
pub fn confirm_health_if_stable_in(
    state_path: &Path,
    now_epoch_secs: u64,
) -> Result<bool, UpdaterError> {
    let mut state = load_or_init_state_from(state_path)?;
    let Some(ref pending) = state.pending_update else {
        return Ok(false);
    };
    let Some(ready_at) = pending.main_ready_at_epoch_secs else {
        return Ok(false);
    };
    if now_epoch_secs.saturating_sub(ready_at) < pending.stability_window_secs {
        return Ok(false);
    }
    state.last_healthy_version = Some(pending.target_version.clone());
    state.pending_update = None;
    save_state_to(state_path, &state)?;
    Ok(true)
}

/// Hook called by `desktop::hibernate::main_ready` when the `"main"` webview
/// signals readiness. Records readiness and schedules the stability-window
/// health confirmation without blocking the UI thread.
pub fn on_main_ready() {
    let Ok(state_path) = default_state_path() else {
        return;
    };
    let now = unix_secs_now();
    if let Ok(true) = mark_main_ready_in(&state_path, now) {
        let window_secs = load_or_init_state_from(&state_path)
            .ok()
            .and_then(|s| s.pending_update.map(|p| p.stability_window_secs))
            .unwrap_or(DEFAULT_STABILITY_WINDOW_SECS);
        let _ = std::thread::Builder::new()
            .name("waylode-updater-health".to_string())
            .spawn(move || {
                std::thread::sleep(Duration::from_secs(window_secs));
                let _ = confirm_health_if_stable_in(&state_path, unix_secs_now());
            });
    }
}

// ---------------------------------------------------------------------------
// Busy-Workload Restart Readiness
// ---------------------------------------------------------------------------

/// Evaluates whether the app may prompt to restart and apply `update`,
/// checking enterprise `policy.json` first and deferring while active builds,
/// agent runs, or git mutations hold leases. Live terminals managed by
/// `waylode-ptyd` survive restart and do NOT block readiness.
pub fn evaluate_update_readiness(
    version: &str,
    channel: ReleaseChannel,
    workload: &BusyWorkloadSnapshot,
) -> UpdateReadiness {
    evaluate_update_readiness_with_policy(version, channel, workload, &load_enterprise_policy())
}

pub fn evaluate_update_readiness_with_policy(
    version: &str,
    channel: ReleaseChannel,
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

// ---------------------------------------------------------------------------
// High-Level Check & Install Orchestration (for Tauri Commands)
// ---------------------------------------------------------------------------

/// Runs a signed manifest check for the active channel using `eligibility`.
pub async fn check_for_signed_update(
    manual: bool,
    eligibility: &dyn ChannelEligibility,
) -> UpdaterCheckResponse {
    let install_method = crate::updates::detect_install_method().to_string();
    let target_key = current_platform_target_key(
        std::env::consts::OS,
        std::env::consts::ARCH,
        &install_method,
    );
    let in_app_supported = target_key.is_some();

    let policy = load_enterprise_policy();
    let channel_path = match default_channel_path() {
        Ok(p) => p,
        Err(e) => {
            return UpdaterCheckResponse {
                current_version: CURRENT_VERSION.to_string(),
                channel: ReleaseChannel::Stable,
                checked: false,
                update_available: false,
                latest_version: None,
                notes: None,
                notes_url: None,
                critical: false,
                halted: false,
                rollout_deferred: false,
                install_method,
                in_app_supported,
                error: Some(e.to_string()),
            };
        }
    };
    let channel = match load_channel_with_policy(&channel_path, &policy) {
        Ok(c) => c,
        Err(e) => {
            return UpdaterCheckResponse {
                current_version: CURRENT_VERSION.to_string(),
                channel: ReleaseChannel::Stable,
                checked: false,
                update_available: false,
                latest_version: None,
                notes: None,
                notes_url: None,
                critical: false,
                halted: false,
                rollout_deferred: false,
                install_method,
                in_app_supported,
                error: Some(e.to_string()),
            };
        }
    };

    if let Err(e) = eligibility.check_channel(channel) {
        return UpdaterCheckResponse {
            current_version: CURRENT_VERSION.to_string(),
            channel,
            checked: false,
            update_available: false,
            latest_version: None,
            notes: None,
            notes_url: None,
            critical: false,
            halted: false,
            rollout_deferred: false,
            install_method,
            in_app_supported,
            error: Some(e.to_string()),
        };
    }

    let manifest_url = match &policy {
        PolicyLoadOutcome::Loaded { policy: p, .. } => p
            .custom_update_base_url
            .as_deref()
            .map(|base| {
                format!(
                    "{}/{}",
                    base.trim_end_matches('/'),
                    channel.manifest_filename()
                )
            })
            .unwrap_or_else(|| channel.default_manifest_url()),
        _ => channel.default_manifest_url(),
    };

    let manifest_json = match fetch_channel_manifest_async(&manifest_url).await {
        Ok(Some(json)) => json,
        Ok(None) => {
            // HTTP 404 on a rolling channel manifest means "no update", not an error.
            return UpdaterCheckResponse {
                current_version: CURRENT_VERSION.to_string(),
                channel,
                checked: true,
                update_available: false,
                latest_version: Some(CURRENT_VERSION.to_string()),
                notes: None,
                notes_url: None,
                critical: false,
                halted: false,
                rollout_deferred: false,
                install_method,
                in_app_supported,
                error: None,
            };
        }
        Err(e) => {
            return UpdaterCheckResponse {
                current_version: CURRENT_VERSION.to_string(),
                channel,
                checked: false,
                update_available: false,
                latest_version: None,
                notes: None,
                notes_url: None,
                critical: false,
                halted: false,
                rollout_deferred: false,
                install_method,
                in_app_supported,
                error: Some(e.to_string()),
            };
        }
    };

    let pubkey = match embedded_updater_pubkey() {
        Ok(k) => k,
        Err(e) => {
            return UpdaterCheckResponse {
                current_version: CURRENT_VERSION.to_string(),
                channel,
                checked: false,
                update_available: false,
                latest_version: None,
                notes: None,
                notes_url: None,
                critical: false,
                halted: false,
                rollout_deferred: false,
                install_method,
                in_app_supported,
                error: Some(e.to_string()),
            };
        }
    };
    let state_path = match default_state_path() {
        Ok(p) => p,
        Err(e) => {
            return UpdaterCheckResponse {
                current_version: CURRENT_VERSION.to_string(),
                channel,
                checked: false,
                update_available: false,
                latest_version: None,
                notes: None,
                notes_url: None,
                critical: false,
                halted: false,
                rollout_deferred: false,
                install_method,
                in_app_supported,
                error: Some(e.to_string()),
            };
        }
    };
    let state = match load_or_init_state_from(&state_path) {
        Ok(s) => s,
        Err(e) => {
            return UpdaterCheckResponse {
                current_version: CURRENT_VERSION.to_string(),
                channel,
                checked: false,
                update_available: false,
                latest_version: None,
                notes: None,
                notes_url: None,
                critical: false,
                halted: false,
                rollout_deferred: false,
                install_method,
                in_app_supported,
                error: Some(e.to_string()),
            };
        }
    };

    let effective_target = target_key.as_deref().unwrap_or("darwin-aarch64-app");

    match verify_channel_manifest(
        &manifest_json,
        CURRENT_VERSION,
        channel,
        effective_target,
        &pubkey,
        &policy,
        &state,
        manual,
        eligibility,
    ) {
        Ok(verified) => UpdaterCheckResponse {
            current_version: CURRENT_VERSION.to_string(),
            channel,
            checked: true,
            update_available: true,
            latest_version: Some(verified.version),
            notes: Some(verified.notes),
            notes_url: Some(verified.notes_url),
            critical: verified.critical,
            halted: false,
            rollout_deferred: false,
            install_method,
            in_app_supported,
            error: None,
        },
        Err(UpdaterError::DowngradeRefused { .. }) => UpdaterCheckResponse {
            current_version: CURRENT_VERSION.to_string(),
            channel,
            checked: true,
            update_available: false,
            latest_version: Some(CURRENT_VERSION.to_string()),
            notes: None,
            notes_url: None,
            critical: false,
            halted: false,
            rollout_deferred: false,
            install_method,
            in_app_supported,
            error: None,
        },
        Err(UpdaterError::ReleaseHalted(_)) => UpdaterCheckResponse {
            current_version: CURRENT_VERSION.to_string(),
            channel,
            checked: true,
            update_available: false,
            latest_version: None,
            notes: None,
            notes_url: None,
            critical: false,
            halted: true,
            rollout_deferred: false,
            install_method,
            in_app_supported,
            error: None,
        },
        Err(UpdaterError::RolloutDeferred { .. }) => UpdaterCheckResponse {
            current_version: CURRENT_VERSION.to_string(),
            channel,
            checked: true,
            update_available: false,
            latest_version: None,
            notes: None,
            notes_url: None,
            critical: false,
            halted: false,
            rollout_deferred: true,
            install_method,
            in_app_supported,
            error: None,
        },
        Err(e) => UpdaterCheckResponse {
            current_version: CURRENT_VERSION.to_string(),
            channel,
            checked: false,
            update_available: false,
            latest_version: None,
            notes: None,
            notes_url: None,
            critical: false,
            halted: false,
            rollout_deferred: false,
            install_method,
            in_app_supported,
            error: Some(e.to_string()),
        },
    }
}

/// Evaluates readiness and stages/applies the verified update for the active
/// channel, deferring restart while builds, agents, or git mutations are busy.
pub async fn install_signed_update(
    workload: BusyWorkloadSnapshot,
    eligibility: &dyn ChannelEligibility,
) -> UpdaterInstallResponse {
    let install_method = crate::updates::detect_install_method();
    let Some(target_key) =
        current_platform_target_key(std::env::consts::OS, std::env::consts::ARCH, install_method)
    else {
        return UpdaterInstallResponse {
            installed: false,
            status: "unsupported_install_method".to_string(),
            target_version: None,
            used_delta: false,
            ready_to_restart: false,
            defer_reasons: vec![],
            terminals_preserved_by_ptyd: true,
            error: Some(
                UpdaterError::UnsupportedInstallMethod(install_method.to_string()).to_string(),
            ),
        };
    };

    let policy = load_enterprise_policy();
    let channel = match default_channel_path().and_then(|p| load_channel_with_policy(&p, &policy)) {
        Ok(c) => c,
        Err(e) => {
            return UpdaterInstallResponse {
                installed: false,
                status: "error".to_string(),
                target_version: None,
                used_delta: false,
                ready_to_restart: false,
                defer_reasons: vec![],
                terminals_preserved_by_ptyd: true,
                error: Some(e.to_string()),
            };
        }
    };

    let manifest_url = match &policy {
        PolicyLoadOutcome::Loaded { policy: p, .. } => p
            .custom_update_base_url
            .as_deref()
            .map(|base| {
                format!(
                    "{}/{}",
                    base.trim_end_matches('/'),
                    channel.manifest_filename()
                )
            })
            .unwrap_or_else(|| channel.default_manifest_url()),
        _ => channel.default_manifest_url(),
    };

    let manifest_json = match fetch_channel_manifest_async(&manifest_url).await {
        Ok(Some(j)) => j,
        Ok(None) => {
            return UpdaterInstallResponse {
                installed: false,
                status: "up_to_date".to_string(),
                target_version: None,
                used_delta: false,
                ready_to_restart: false,
                defer_reasons: vec![],
                terminals_preserved_by_ptyd: true,
                error: None,
            };
        }
        Err(e) => {
            return UpdaterInstallResponse {
                installed: false,
                status: "error".to_string(),
                target_version: None,
                used_delta: false,
                ready_to_restart: false,
                defer_reasons: vec![],
                terminals_preserved_by_ptyd: true,
                error: Some(e.to_string()),
            };
        }
    };

    let pubkey = match embedded_updater_pubkey() {
        Ok(k) => k,
        Err(e) => {
            return UpdaterInstallResponse {
                installed: false,
                status: "error".to_string(),
                target_version: None,
                used_delta: false,
                ready_to_restart: false,
                defer_reasons: vec![],
                terminals_preserved_by_ptyd: true,
                error: Some(e.to_string()),
            };
        }
    };
    let state_path = match default_state_path() {
        Ok(p) => p,
        Err(e) => {
            return UpdaterInstallResponse {
                installed: false,
                status: "error".to_string(),
                target_version: None,
                used_delta: false,
                ready_to_restart: false,
                defer_reasons: vec![],
                terminals_preserved_by_ptyd: true,
                error: Some(e.to_string()),
            };
        }
    };
    let mut state = match load_or_init_state_from(&state_path) {
        Ok(s) => s,
        Err(e) => {
            return UpdaterInstallResponse {
                installed: false,
                status: "error".to_string(),
                target_version: None,
                used_delta: false,
                ready_to_restart: false,
                defer_reasons: vec![],
                terminals_preserved_by_ptyd: true,
                error: Some(e.to_string()),
            };
        }
    };

    let verified = match verify_channel_manifest(
        &manifest_json,
        CURRENT_VERSION,
        channel,
        &target_key,
        &pubkey,
        &policy,
        &state,
        true,
        eligibility,
    ) {
        Ok(v) => v,
        Err(e) => {
            return UpdaterInstallResponse {
                installed: false,
                status: "rejected".to_string(),
                target_version: None,
                used_delta: false,
                ready_to_restart: false,
                defer_reasons: vec![],
                terminals_preserved_by_ptyd: true,
                error: Some(e.to_string()),
            };
        }
    };

    let readiness = evaluate_update_readiness_with_policy(
        &verified.version,
        verified.channel,
        &workload,
        &policy,
    );
    if !readiness.ready_to_restart {
        return UpdaterInstallResponse {
            installed: false,
            status: readiness.status,
            target_version: Some(verified.version),
            used_delta: false,
            ready_to_restart: false,
            defer_reasons: readiness.defer_reasons,
            terminals_preserved_by_ptyd: true,
            error: None,
        };
    }

    let staging_dir = match default_waylode_config_dir() {
        Ok(d) => d.join("staging").join(&verified.version),
        Err(e) => {
            return UpdaterInstallResponse {
                installed: false,
                status: "error".to_string(),
                target_version: Some(verified.version),
                used_delta: false,
                ready_to_restart: false,
                defer_reasons: vec![],
                terminals_preserved_by_ptyd: true,
                error: Some(e.to_string()),
            };
        }
    };
    let staged_payload = staging_dir.join(&verified.file);
    if let Err(e) = download_and_verify_payload_async(
        &verified.url,
        &verified.sha256,
        &verified.file,
        &verified.version,
        &verified.signature,
        &pubkey,
        &staged_payload,
    )
    .await
    {
        return UpdaterInstallResponse {
            installed: false,
            status: "verification_failed".to_string(),
            target_version: Some(verified.version),
            used_delta: false,
            ready_to_restart: false,
            defer_reasons: vec![],
            terminals_preserved_by_ptyd: true,
            error: Some(e.to_string()),
        };
    }

    let apply_result: Result<(String, String), UpdaterError> = match install_method {
        "macos_app" => {
            let extract_dir = staging_dir.join("extracted");
            extract_tar_gz_safely(&staged_payload, &extract_dir).and_then(|_| {
                let target_app = PathBuf::from("/Applications/Waylode.app");
                let backup =
                    apply_macos_bundle_swap(&extract_dir.join("Waylode.app"), &target_app)?;
                Ok((
                    target_app.to_string_lossy().into_owned(),
                    backup.to_string_lossy().into_owned(),
                ))
            })
        }
        "linux_appimage" => match std::env::var_os("APPIMAGE").map(PathBuf::from) {
            Some(current_appimage) => apply_linux_appimage_swap(&staged_payload, &current_appimage)
                .map(|backup| {
                    (
                        current_appimage.to_string_lossy().into_owned(),
                        backup.to_string_lossy().into_owned(),
                    )
                }),
            None => Err(UpdaterError::ApplyFailed(
                "APPIMAGE environment variable is unset".to_string(),
            )),
        },
        "windows_installer" => {
            let prev = state.previous_windows_installer.as_deref().map(Path::new);
            prepare_windows_installer_handoff(&staged_payload, prev).and_then(|plan| {
                Command::new(&plan.program)
                    .args(&plan.args)
                    .spawn()
                    .map_err(|e| {
                        UpdaterError::ApplyFailed(format!(
                            "failed to launch Windows installer: {e}"
                        ))
                    })?;
                state.previous_windows_installer =
                    Some(staged_payload.to_string_lossy().into_owned());
                Ok((
                    staged_payload.to_string_lossy().into_owned(),
                    plan.previous_installer
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ))
            })
        }
        other => Err(UpdaterError::UnsupportedInstallMethod(other.to_string())),
    };

    match apply_result {
        Ok((installed_path, backup_path)) => {
            state.pending_update = Some(PendingUpdate {
                target_version: verified.version.clone(),
                previous_version: CURRENT_VERSION.to_string(),
                channel: verified.channel,
                installed_path,
                backup_path,
                launch_attempts: 0,
                failed_launches: 0,
                launch_in_progress: false,
                main_ready_at_epoch_secs: None,
                stability_window_secs: DEFAULT_STABILITY_WINDOW_SECS,
            });
            let _ = save_state_to(&state_path, &state);
            UpdaterInstallResponse {
                installed: true,
                status: "staged_ready_to_restart".to_string(),
                target_version: Some(verified.version),
                used_delta: false,
                ready_to_restart: true,
                defer_reasons: vec![],
                terminals_preserved_by_ptyd: true,
                error: None,
            }
        }
        Err(e) => UpdaterInstallResponse {
            installed: false,
            status: "apply_failed".to_string(),
            target_version: Some(verified.version),
            used_delta: false,
            ready_to_restart: false,
            defer_reasons: vec![],
            terminals_preserved_by_ptyd: true,
            error: Some(e.to_string()),
        },
    }
}

// ---------------------------------------------------------------------------
// Comprehensive Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enterprise_policy::EnterprisePolicy;
    use ed25519_dalek::{Signer, SigningKey};

    fn make_minisign_keypair(
        seed: [u8; 32],
        key_id: [u8; 8],
    ) -> (SigningKey, String, MinisignPublicKey) {
        let signing = SigningKey::from_bytes(&seed);
        let mut raw_pk = Vec::with_capacity(42);
        raw_pk.extend_from_slice(b"Ed");
        raw_pk.extend_from_slice(&key_id);
        raw_pk.extend_from_slice(signing.verifying_key().as_bytes());
        let inner = base64::engine::general_purpose::STANDARD.encode(&raw_pk);
        let box_text = format!("untrusted comment: minisign public key\n{inner}\n");
        let b64 = base64::engine::general_purpose::STANDARD.encode(box_text.as_bytes());
        let parsed = parse_minisign_pubkey(&b64).expect("parse generated pubkey");
        (signing, b64, parsed)
    }

    fn minisign_sign(
        signing: &SigningKey,
        key_id: [u8; 8],
        file: &str,
        version: &str,
        content: &[u8],
        prehashed: bool,
    ) -> String {
        let alg = if prehashed { b"ED" } else { b"Ed" };
        let sig = if prehashed {
            let digest = blake2b_512(content);
            signing.sign(&digest)
        } else {
            signing.sign(content)
        };
        let mut body = Vec::with_capacity(74);
        body.extend_from_slice(alg);
        body.extend_from_slice(&key_id);
        body.extend_from_slice(&sig.to_bytes());

        let trusted = format!("timestamp:1700000000\tfile:{file}\tversion:{version}");
        let mut global_msg = Vec::with_capacity(64 + trusted.len());
        global_msg.extend_from_slice(&sig.to_bytes());
        global_msg.extend_from_slice(trusted.as_bytes());
        let global_sig = signing.sign(&global_msg);

        let box_text = format!(
            "untrusted comment: signature from waylode test\n{}\ntrusted comment: {}\n{}\n",
            base64::engine::general_purpose::STANDARD.encode(&body),
            trusted,
            base64::engine::general_purpose::STANDARD.encode(global_sig.to_bytes()),
        );
        base64::engine::general_purpose::STANDARD.encode(box_text.as_bytes())
    }

    fn build_signed_manifest_fixture(
        signing: &SigningKey,
        key_id: [u8; 8],
        version: &str,
        channel: ReleaseChannel,
        meta_channels: Vec<ReleaseChannel>,
        payload: &[u8],
        halted: bool,
        rollout_percent: u8,
        prehashed: bool,
    ) -> (String, SignedUpdateMeta) {
        let target = "darwin-aarch64-app";
        let file = format!("Waylode_{version}_universal.app.tar.gz");
        let notes = format!("Release notes for {version}");
        let payload_sha = sha256_hex(payload);

        let mut meta_platforms = BTreeMap::new();
        meta_platforms.insert(
            target.to_string(),
            SignedPlatformMeta {
                file: file.clone(),
                sha256: payload_sha,
            },
        );
        let meta = SignedUpdateMeta {
            schema: WAYLODE_MANIFEST_SCHEMA,
            version: version.to_string(),
            channels: meta_channels,
            min_supported: None,
            critical: false,
            notes_sha256: sha256_hex(notes.as_bytes()),
            platforms: meta_platforms,
            deltas: BTreeMap::new(),
        };
        let meta_text = serde_json::to_string(&meta).unwrap();
        let meta_file = format!("Waylode_{version}_update-meta.json");
        let meta_sig = minisign_sign(
            signing,
            key_id,
            &meta_file,
            version,
            meta_text.as_bytes(),
            prehashed,
        );
        let payload_sig = minisign_sign(signing, key_id, &file, version, payload, prehashed);

        let mut platforms = BTreeMap::new();
        platforms.insert(
            target.to_string(),
            PlatformEntry {
                signature: payload_sig,
                url: format!(
                    "https://github.com/{DEFAULT_RELEASE_REPO}/releases/download/v{version}/{file}"
                ),
            },
        );
        let manifest = ChannelManifest {
            version: version.to_string(),
            notes,
            pub_date: Some("2026-12-01T00:00:00Z".to_string()),
            platforms,
            waylode: WaylodeManifestBlock {
                schema: WAYLODE_MANIFEST_SCHEMA,
                channel,
                halted,
                halt_reason: if halted {
                    "regression".to_string()
                } else {
                    String::new()
                },
                rollout: RolloutConfig {
                    percent: rollout_percent,
                },
                notes_url: format!(
                    "https://github.com/{DEFAULT_RELEASE_REPO}/releases/tag/v{version}"
                ),
                meta: base64::engine::general_purpose::STANDARD.encode(meta_text.as_bytes()),
                meta_sig,
            },
        };
        (serde_json::to_string(&manifest).unwrap(), meta)
    }

    fn build_ustar_entry(path: &str, typeflag: u8, data: &[u8], linkname: &str) -> Vec<u8> {
        let mut header = [0u8; 512];
        let path_bytes = path.as_bytes();
        header[..path_bytes.len()].copy_from_slice(path_bytes);
        header[100..107].copy_from_slice(b"0000755");
        header[108..115].copy_from_slice(b"0000000");
        header[116..123].copy_from_slice(b"0000000");
        let size_oct = format!("{:011o}", data.len());
        header[124..135].copy_from_slice(size_oct.as_bytes());
        header[136..147].copy_from_slice(b"00000000000");
        header[148..156].copy_from_slice(b"        ");
        header[156] = typeflag;
        let link_bytes = linkname.as_bytes();
        header[157..157 + link_bytes.len()].copy_from_slice(link_bytes);
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let cksum: u32 = header.iter().map(|&b| b as u32).sum();
        let cksum_str = format!("{cksum:06o}\0 ");
        header[148..156].copy_from_slice(cksum_str.as_bytes());

        let mut out = Vec::new();
        out.extend_from_slice(&header);
        out.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        out.extend(std::iter::repeat_n(0u8, pad));
        out
    }

    #[test]
    fn blake2b_512_matches_rfc7693_vectors() {
        // RFC 7693 empty string vector
        assert_eq!(
            hex_encode(&blake2b_512(b"")),
            "786a02f742015903c6c6fd852552d272912f4740e15847618a86e217f71f5419d25e1031afee585313896444934eb04b903a685b1448b755d56f701afe9be2ce"
        );
        // RFC 7693 "abc" vector
        assert_eq!(
            hex_encode(&blake2b_512(b"abc")),
            "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d17d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"
        );
    }

    #[test]
    fn embedded_tauri_conf_pubkey_parses_cleanly() {
        let pk = embedded_updater_pubkey().expect("embedded pubkey must parse");
        assert_eq!(pk.key_id.len(), 8);
    }

    #[test]
    fn minisign_verifies_pure_and_prehashed_and_rejects_tampering() {
        let (signing, _b64, pubkey) = make_minisign_keypair([11u8; 32], *b"KEYID001");
        let (_other_signing, _other_b64, other_pubkey) =
            make_minisign_keypair([22u8; 32], *b"KEYID001");
        let payload = b"waylode-signed-installer-bytes";

        for prehashed in [false, true] {
            let sig = minisign_sign(
                &signing,
                *b"KEYID001",
                "Waylode_0.3.0_universal.app.tar.gz",
                "0.3.0",
                payload,
                prehashed,
            );
            verify_minisign_signature(
                &sig,
                "Waylode_0.3.0_universal.app.tar.gz",
                "0.3.0",
                Some(payload),
                &pubkey,
            )
            .expect("valid signature");

            // Tampered archive bytes must fail.
            assert!(matches!(
                verify_minisign_signature(
                    &sig,
                    "Waylode_0.3.0_universal.app.tar.gz",
                    "0.3.0",
                    Some(b"tampered-bytes"),
                    &pubkey,
                ),
                Err(UpdaterError::InvalidSignature(_))
            ));

            // Wrong verifying key must fail.
            assert!(matches!(
                verify_minisign_signature(
                    &sig,
                    "Waylode_0.3.0_universal.app.tar.gz",
                    "0.3.0",
                    Some(payload),
                    &other_pubkey,
                ),
                Err(UpdaterError::InvalidSignature(_))
            ));

            // Wrong version in trusted comment must fail.
            assert!(matches!(
                verify_minisign_signature(
                    &sig,
                    "Waylode_0.3.0_universal.app.tar.gz",
                    "0.4.0",
                    Some(payload),
                    &pubkey,
                ),
                Err(UpdaterError::InvalidSignature(_))
            ));
        }
    }

    #[test]
    fn rejects_downgrade_equal_version_forged_meta_sig_and_channel_confusion() {
        let (signing, _b64, pubkey) = make_minisign_keypair([33u8; 32], *b"KEYID002");
        let payload = b"installer-payload";
        let state = UpdaterState {
            schema_version: 1,
            install_id: "00112233445566778899aabbccddeeff".to_string(),
            last_healthy_version: Some("0.2.5".to_string()),
            pending_update: None,
            skipped_versions: vec![],
            last_rollback: None,
            previous_windows_installer: None,
        };

        // Valid upgrade > current and > last_healthy_version succeeds.
        let (ok_json, _) = build_signed_manifest_fixture(
            &signing,
            *b"KEYID002",
            "0.3.0",
            ReleaseChannel::Stable,
            vec![ReleaseChannel::Stable, ReleaseChannel::Labs],
            payload,
            false,
            100,
            true,
        );
        let verified = verify_channel_manifest(
            &ok_json,
            "0.2.0",
            ReleaseChannel::Stable,
            "darwin-aarch64-app",
            &pubkey,
            &PolicyLoadOutcome::Absent,
            &state,
            false,
            &CoreChannelEligibility,
        )
        .expect("valid upgrade");
        assert_eq!(verified.version, "0.3.0");

        // Downgrade below current_version fails with DowngradeRefused.
        let (older_json, _) = build_signed_manifest_fixture(
            &signing,
            *b"KEYID002",
            "0.1.9",
            ReleaseChannel::Stable,
            vec![ReleaseChannel::Stable],
            payload,
            false,
            100,
            false,
        );
        assert!(matches!(
            verify_channel_manifest(
                &older_json,
                "0.2.0",
                ReleaseChannel::Stable,
                "darwin-aarch64-app",
                &pubkey,
                &PolicyLoadOutcome::Absent,
                &state,
                false,
                &CoreChannelEligibility,
            ),
            Err(UpdaterError::DowngradeRefused { .. })
        ));

        // Equal to current_version fails with DowngradeRefused.
        let (equal_json, _) = build_signed_manifest_fixture(
            &signing,
            *b"KEYID002",
            "0.2.0",
            ReleaseChannel::Stable,
            vec![ReleaseChannel::Stable],
            payload,
            false,
            100,
            false,
        );
        assert!(matches!(
            verify_channel_manifest(
                &equal_json,
                "0.2.0",
                ReleaseChannel::Stable,
                "darwin-aarch64-app",
                &pubkey,
                &PolicyLoadOutcome::Absent,
                &state,
                false,
                &CoreChannelEligibility,
            ),
            Err(UpdaterError::DowngradeRefused { .. })
        ));

        // Below last_healthy_version (0.2.5) fails with DowngradeRefused even if > current (0.2.0).
        let (below_healthy_json, _) = build_signed_manifest_fixture(
            &signing,
            *b"KEYID002",
            "0.2.4",
            ReleaseChannel::Stable,
            vec![ReleaseChannel::Stable],
            payload,
            false,
            100,
            false,
        );
        assert!(matches!(
            verify_channel_manifest(
                &below_healthy_json,
                "0.2.0",
                ReleaseChannel::Stable,
                "darwin-aarch64-app",
                &pubkey,
                &PolicyLoadOutcome::Absent,
                &state,
                false,
                &CoreChannelEligibility,
            ),
            Err(UpdaterError::DowngradeRefused { .. })
        ));

        // Labs build on stable channel is refused.
        let (labs_json, _) = build_signed_manifest_fixture(
            &signing,
            *b"KEYID002",
            "0.3.0-beta.1",
            ReleaseChannel::Labs,
            vec![ReleaseChannel::Labs],
            payload,
            false,
            100,
            false,
        );
        assert!(matches!(
            verify_channel_manifest(
                &labs_json,
                "0.2.0",
                ReleaseChannel::Stable,
                "darwin-aarch64-app",
                &pubkey,
                &PolicyLoadOutcome::Absent,
                &state,
                false,
                &CoreChannelEligibility,
            ),
            Err(UpdaterError::ChannelMismatch { .. })
        ));

        // Forged waylode.meta_sig fails closed.
        let mut forged: ChannelManifest = serde_json::from_str(&ok_json).unwrap();
        forged.waylode.meta_sig = minisign_sign(
            &signing,
            *b"KEYID002",
            "Waylode_0.3.0_update-meta.json",
            "0.3.0",
            b"forged-meta",
            false,
        );
        let forged_json = serde_json::to_string(&forged).unwrap();
        assert!(matches!(
            verify_channel_manifest(
                &forged_json,
                "0.2.0",
                ReleaseChannel::Stable,
                "darwin-aarch64-app",
                &pubkey,
                &PolicyLoadOutcome::Absent,
                &state,
                false,
                &CoreChannelEligibility,
            ),
            Err(UpdaterError::InvalidSignature(_))
        ));
    }

    struct TestTempDir(PathBuf);

    impl TestTempDir {
        fn new(prefix: &str) -> Self {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "waylode-updater-test-{prefix}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn channel_switch_persists_0600_refuses_symlinks_migrates_legacy_and_honors_policy() {
        let dir = TestTempDir::new("channel-switch");
        let path = dir.path().join("channel.json");

        assert_eq!(load_channel_from(&path).unwrap(), ReleaseChannel::Stable);
        save_channel_to(&path, ReleaseChannel::Labs).unwrap();
        assert_eq!(load_channel_from(&path).unwrap(), ReleaseChannel::Labs);

        // Read-only legacy migration maps beta and preview -> Labs, while strict parse rejects them.
        assert!(ReleaseChannel::parse("beta").is_err());
        assert!(ReleaseChannel::parse("preview").is_err());
        assert_eq!(
            ReleaseChannel::parse_migrating_legacy("beta").unwrap(),
            ReleaseChannel::Labs
        );
        assert_eq!(
            ReleaseChannel::parse_migrating_legacy("preview").unwrap(),
            ReleaseChannel::Labs
        );
        write_private_atomic(&path, br#"{"channel":"preview"}"#).unwrap();
        assert_eq!(load_channel_from(&path).unwrap(), ReleaseChannel::Labs);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);

            let symlink_path = dir.path().join("channel-link.json");
            std::os::unix::fs::symlink(&path, &symlink_path).unwrap();
            assert!(load_channel_from(&symlink_path).is_err());
            assert!(save_channel_to(&symlink_path, ReleaseChannel::Stable).is_err());
        }

        // Enterprise policy lock rejects channel switches.
        let locked = PolicyLoadOutcome::Loaded {
            policy: EnterprisePolicy {
                pinned_channel: Some("stable".to_string()),
                ..EnterprisePolicy::default()
            },
            path: dir.path().join("policy.json"),
        };
        assert!(matches!(
            save_channel_with_policy_and_eligibility(
                &path,
                ReleaseChannel::Labs,
                &locked,
                &CoreChannelEligibility,
            ),
            Err(UpdaterError::ChannelLockedByPolicy {
                pinned: ReleaseChannel::Stable,
                ..
            })
        ));
    }

    #[test]
    fn tar_extraction_rejects_path_traversal_and_escaping_symlinks() {
        let dir = TestTempDir::new("tar-safety");
        let mut traversal_tar = build_ustar_entry("../evil.txt", b'0', b"pwned", "");
        traversal_tar.extend(std::iter::repeat_n(0u8, 1024));
        assert!(matches!(
            extract_tar_safely(&traversal_tar, dir.path(), 1024 * 1024),
            Err(UpdaterError::ArchiveSafety(_))
        ));

        let mut symlink_tar =
            build_ustar_entry("Waylode.app/escape", b'2', b"", "../../etc/passwd");
        symlink_tar.extend(std::iter::repeat_n(0u8, 1024));
        assert!(matches!(
            extract_tar_safely(&symlink_tar, dir.path(), 1024 * 1024),
            Err(UpdaterError::ArchiveSafety(_))
        ));
    }

    #[test]
    fn failed_launch_rollback_restores_bundle_skips_version_and_clears_on_healthy_boot() {
        let dir = TestTempDir::new("rollback");
        let state_path = dir.path().join("updater-state.json");
        let installed = dir.path().join("Waylode.AppImage");
        let backup = dir.path().join("Waylode.AppImage.prev");
        fs::write(&installed, b"broken-v0.3.0").unwrap();
        fs::write(&backup, b"good-v0.2.0").unwrap();

        let mut state = UpdaterState::new_random().unwrap();
        state.last_healthy_version = Some("0.2.0".to_string());
        state.pending_update = Some(PendingUpdate {
            target_version: "0.3.0".to_string(),
            previous_version: "0.2.0".to_string(),
            channel: ReleaseChannel::Stable,
            installed_path: installed.to_string_lossy().into_owned(),
            backup_path: backup.to_string_lossy().into_owned(),
            launch_attempts: 0,
            failed_launches: 0,
            launch_in_progress: false,
            main_ready_at_epoch_secs: None,
            stability_window_secs: 15,
        });
        save_state_to(&state_path, &state).unwrap();

        // First failed launch before cmd_main_ready does not roll back yet.
        let r1 = record_failed_launch_and_maybe_rollback(&state_path, 1000).unwrap();
        assert!(matches!(
            r1,
            LaunchSupervisionOutcome::PendingVerification {
                failed_launches: 1,
                ..
            }
        ));
        assert_eq!(fs::read(&installed).unwrap(), b"broken-v0.3.0");

        // Second failed launch restores previous bundle and adds 0.3.0 to skip list.
        let r2 = record_failed_launch_and_maybe_rollback(&state_path, 1005).unwrap();
        assert!(matches!(r2, LaunchSupervisionOutcome::RolledBack(_)));
        assert_eq!(fs::read(&installed).unwrap(), b"good-v0.2.0");

        let after = load_or_init_state_from(&state_path).unwrap();
        assert!(after.pending_update.is_none());
        assert!(after.skipped_versions.contains(&"0.3.0".to_string()));
        assert!(after.last_rollback.is_some());

        // Healthy boot flow: must wait for stability window after cmd_main_ready.
        let mut state2 = after;
        state2.pending_update = Some(PendingUpdate {
            target_version: "0.3.1".to_string(),
            previous_version: "0.2.0".to_string(),
            channel: ReleaseChannel::Stable,
            installed_path: installed.to_string_lossy().into_owned(),
            backup_path: backup.to_string_lossy().into_owned(),
            launch_attempts: 1,
            failed_launches: 0,
            launch_in_progress: true,
            main_ready_at_epoch_secs: None,
            stability_window_secs: 15,
        });
        save_state_to(&state_path, &state2).unwrap();

        assert!(!confirm_health_if_stable_in(&state_path, 2000).unwrap());
        assert!(mark_main_ready_in(&state_path, 2000).unwrap());
        assert!(!confirm_health_if_stable_in(&state_path, 2010).unwrap());
        assert!(confirm_health_if_stable_in(&state_path, 2015).unwrap());

        let healthy = load_or_init_state_from(&state_path).unwrap();
        assert!(healthy.pending_update.is_none());
        assert_eq!(healthy.last_healthy_version.as_deref(), Some("0.3.1"));
    }

    #[test]
    fn staged_rollout_halt_delta_fallback_and_busy_deferral_are_deterministic() {
        let (signing, _b64, pubkey) = make_minisign_keypair([44u8; 32], *b"KEYID003");
        let base_bytes = b"waylode-base-bundle-0.2.0";
        let target_bytes = b"waylode-base-bundle-0.2.0-upgraded-to-0.3.0";
        let delta_bytes = encode_delta(base_bytes, target_bytes);
        let state = UpdaterState {
            schema_version: 1,
            install_id: "fixed-install-id".to_string(),
            last_healthy_version: None,
            pending_update: None,
            skipped_versions: vec![],
            last_rollback: None,
            previous_windows_installer: None,
        };

        // Halted release is suppressed on automatic check.
        let (halted_json, _) = build_signed_manifest_fixture(
            &signing,
            *b"KEYID003",
            "0.3.0",
            ReleaseChannel::Stable,
            vec![ReleaseChannel::Stable],
            target_bytes,
            true,
            100,
            false,
        );
        assert!(matches!(
            verify_channel_manifest(
                &halted_json,
                "0.2.0",
                ReleaseChannel::Stable,
                "darwin-aarch64-app",
                &pubkey,
                &PolicyLoadOutcome::Absent,
                &state,
                false,
                &CoreChannelEligibility,
            ),
            Err(UpdaterError::ReleaseHalted(_))
        ));

        // 0% rollout defers automatic check deterministically.
        let (zero_rollout_json, _) = build_signed_manifest_fixture(
            &signing,
            *b"KEYID003",
            "0.3.0",
            ReleaseChannel::Stable,
            vec![ReleaseChannel::Stable],
            target_bytes,
            false,
            0,
            false,
        );
        assert!(matches!(
            verify_channel_manifest(
                &zero_rollout_json,
                "0.2.0",
                ReleaseChannel::Stable,
                "darwin-aarch64-app",
                &pubkey,
                &PolicyLoadOutcome::Absent,
                &state,
                false,
                &CoreChannelEligibility,
            ),
            Err(UpdaterError::RolloutDeferred { .. })
        ));

        // Signed delta succeeds, and tampered delta falls back to full signed payload.
        let delta_sig = minisign_sign(
            &signing,
            *b"KEYID003",
            "Waylode_0.3.0.delta",
            "0.3.0",
            &delta_bytes,
            false,
        );
        let target_sig = minisign_sign(
            &signing,
            *b"KEYID003",
            "Waylode_0.3.0_universal.app.tar.gz",
            "0.3.0",
            target_bytes,
            false,
        );
        let update = VerifiedManifestUpdate {
            version: "0.3.0".to_string(),
            channel: ReleaseChannel::Stable,
            target: "darwin-aarch64-app".to_string(),
            file: "Waylode_0.3.0_universal.app.tar.gz".to_string(),
            sha256: sha256_hex(target_bytes),
            url: format!(
                "https://github.com/{DEFAULT_RELEASE_REPO}/releases/download/v0.3.0/Waylode_0.3.0_universal.app.tar.gz"
            ),
            signature: target_sig,
            notes: "notes".to_string(),
            notes_url: format!("https://github.com/{DEFAULT_RELEASE_REPO}/releases/tag/v0.3.0"),
            critical: false,
            min_supported: None,
            signature_verified: true,
            deltas: vec![SignedDeltaEntry {
                from_version: "0.2.0".to_string(),
                from_sha256: sha256_hex(base_bytes),
                to_sha256: sha256_hex(target_bytes),
                file: "Waylode_0.3.0.delta".to_string(),
                url: format!(
                    "https://github.com/{DEFAULT_RELEASE_REPO}/releases/download/v0.3.0/Waylode_0.3.0.delta"
                ),
                signature: delta_sig,
                delta_sha256: sha256_hex(&delta_bytes),
            }],
        };

        let (patched, used_delta) = resolve_payload_with_delta_fallback(
            &update,
            Some(base_bytes),
            &pubkey,
            |_| Ok(delta_bytes.clone()),
            |_| unreachable!("delta should succeed without full download"),
        )
        .unwrap();
        assert!(used_delta);
        assert_eq!(patched, target_bytes);

        let (fallback, used_delta2) = resolve_payload_with_delta_fallback(
            &update,
            Some(base_bytes),
            &pubkey,
            |_| Ok(b"corrupted-delta".to_vec()),
            |_| Ok(target_bytes.to_vec()),
        )
        .unwrap();
        assert!(!used_delta2);
        assert_eq!(fallback, target_bytes);

        // Busy-workload deferral blocks restart on active builds/agents/git mutations,
        // while ptyd terminals alone do not block restart.
        let busy = evaluate_update_readiness_with_policy(
            "0.3.0",
            ReleaseChannel::Stable,
            &BusyWorkloadSnapshot {
                active_build_leases: 1,
                active_agent_runs: 1,
                active_git_mutations: 0,
                ptyd_preserved_terminals: 3,
            },
            &PolicyLoadOutcome::Absent,
        );
        assert!(!busy.ready_to_restart);
        assert_eq!(busy.status, "deferred_busy");
        assert_eq!(busy.defer_reasons.len(), 2);

        let idle_with_ptyd = evaluate_update_readiness_with_policy(
            "0.3.0",
            ReleaseChannel::Stable,
            &BusyWorkloadSnapshot {
                active_build_leases: 0,
                active_agent_runs: 0,
                active_git_mutations: 0,
                ptyd_preserved_terminals: 4,
            },
            &PolicyLoadOutcome::Absent,
        );
        assert!(idle_with_ptyd.ready_to_restart);
        assert_eq!(idle_with_ptyd.status, "ready");
    }
}
