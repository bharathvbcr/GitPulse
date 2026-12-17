//! Local persistence for Team Space state (`team-state.json`) and this host's
//! Ed25519 signing identity (`team-identity.key`).
//!
//! `team-state.json` sits beside `tools.json` in the per-user config directory
//! and holds no secrets: space metadata, roster members, pinned Ed25519 admin
//! public keys, pending invite records, repository attachments, and accepted
//! kill switch state. All writes are atomic (temp file + `sync_all` + rename).

use crate::team::types::{RosterMember, SpaceRole};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use ed25519_dalek::{SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

pub const FILE_NAME: &str = "team-state.json";
pub const IDENTITY_KEY_FILE: &str = "team-identity.key";
pub const MAX_FILE_BYTES: u64 = 512 * 1024;
pub const MAX_ATTACHMENTS: usize = 64;
pub const MAX_SPACES: usize = 32;
pub const MAX_REASON_CHARS: usize = 256;
pub const MAX_SEQ: i64 = (1 << 53) - 1;
const MAX_PATH_BYTES: usize = 4096;
const VERSION: u32 = 1;

pub const PAUSED: &str = "paused";
pub const RUNNING: &str = "running";

/// Why a state file cannot be used. Fixed text so file contents never leak.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateError(pub &'static str);

impl std::fmt::Display for StateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for StateError {}

pub type Result<T> = std::result::Result<T, StateError>;

/// Validates a Team Space or task identifier: non-empty ASCII `[A-Za-z0-9_-]`
/// up to 96 characters (safe in Git ref names and file names).
pub fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 96
        && !id.starts_with('-')
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Validates a canonical account identifier (e.g. `local:<16hex>`, `gh:12345`,
/// `user@example.com`, or handle).
pub fn is_valid_account(account: &str) -> bool {
    let trimmed = account.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 128
        && !trimmed.chars().any(char::is_control)
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
}

/// A repository attached to a Space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    /// Canonical common Git directory: one key for the main checkout and every
    /// linked worktree of it.
    pub repo: String,
    /// The checkout path the person attached, for display.
    pub path: String,
    pub space_id: String,
    /// Unix seconds.
    pub attached_at: i64,
}

/// A kill switch record this machine accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Accepted {
    /// [`PAUSED`] or [`RUNNING`].
    pub state: String,
    pub seq: i64,
    #[serde(default)]
    pub reason: Option<String>,
    pub verified: bool,
    #[serde(default)]
    pub unverified_reason: Option<String>,
    #[serde(default)]
    pub signer_device: Option<String>,
    pub accepted_at: i64,
}

impl Accepted {
    pub fn is_paused(&self) -> bool {
        self.state == PAUSED
    }
}

/// One invite minted for a Space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InviteRecord {
    pub code: String,
    pub space_id: String,
    pub role: String,
    #[serde(default)]
    pub target_account: Option<String>,
    pub created_by: String,
    pub admin_public_key_b64: String,
    pub admin_fingerprint: String,
    pub created_at: i64,
    pub expires_at: i64,
    #[serde(default)]
    pub consumed: bool,
}

fn default_quorum_required() -> u8 {
    1
}

/// Persisted state for one Team Space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceRecord {
    pub name: String,
    #[serde(default)]
    pub require_grants: bool,
    #[serde(default)]
    pub accepted: Option<Accepted>,
    #[serde(default)]
    pub checked_at: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
    /// Pinned admin Ed25519 identity public keys (`account -> base64 32-byte key`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pinned_identities: BTreeMap<String, String>,
    #[serde(default)]
    pub enforce_pause_lock: bool,
    #[serde(default = "default_quorum_required")]
    pub quorum_required: u8,
    #[serde(default)]
    pub require_peer_review: bool,
    /// Local user's role in this Space.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_role: Option<String>,
    /// Roster members for this Space (`account -> RosterMember`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub members: BTreeMap<String, RosterMember>,
    /// Monotonic version of the signed Space roster manifest.
    #[serde(default)]
    pub roster_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat_limit: Option<u32>,
}

impl Default for SpaceRecord {
    fn default() -> Self {
        Self {
            name: String::new(),
            require_grants: false,
            accepted: None,
            checked_at: None,
            last_error: None,
            pinned_identities: BTreeMap::new(),
            enforce_pause_lock: false,
            quorum_required: default_quorum_required(),
            require_peer_review: false,
            local_role: None,
            members: BTreeMap::new(),
            roster_version: 0,
            seat_limit: None,
        }
    }
}

/// Top-level persisted `team-state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamState {
    pub v: u32,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub local_account: Option<String>,
    #[serde(default)]
    pub local_login: Option<String>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub spaces: BTreeMap<String, SpaceRecord>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub invites: BTreeMap<String, InviteRecord>,
}

impl Default for TeamState {
    fn default() -> Self {
        Self {
            v: VERSION,
            device_id: None,
            local_account: None,
            local_login: None,
            attachments: Vec::new(),
            spaces: BTreeMap::new(),
            invites: BTreeMap::new(),
        }
    }
}

impl TeamState {
    /// Finds the Space ID attached to the repository with canonical common Git dir `repo_key`.
    pub fn space_for(&self, repo_key: &str) -> Option<&str> {
        self.attachments
            .iter()
            .find(|a| a.repo == repo_key)
            .map(|a| a.space_id.as_str())
    }

    /// Returns whether `space_id` is currently paused.
    pub fn is_space_paused(&self, space_id: &str) -> bool {
        self.spaces
            .get(space_id)
            .and_then(|s| s.accepted.as_ref())
            .is_some_and(Accepted::is_paused)
    }

    /// Validates invariants so corrupt or tampered state files fail closed.
    pub fn validate(&self) -> Result<()> {
        if self.v != VERSION {
            return Err(StateError("team-state.json has an unsupported version"));
        }
        if self.attachments.len() > MAX_ATTACHMENTS {
            return Err(StateError("team-state.json has too many attachments"));
        }
        if self.spaces.len() > MAX_SPACES {
            return Err(StateError("team-state.json has too many spaces"));
        }
        for att in &self.attachments {
            if att.repo.is_empty()
                || att.repo.len() > MAX_PATH_BYTES
                || att.path.is_empty()
                || att.path.len() > MAX_PATH_BYTES
                || !is_valid_id(&att.space_id)
            {
                return Err(StateError("team-state.json has an invalid attachment"));
            }
        }
        for (space_id, rec) in &self.spaces {
            if !is_valid_id(space_id) {
                return Err(StateError("team-state.json has an invalid space id"));
            }
            if let Some(accepted) = &rec.accepted {
                if (accepted.state != PAUSED && accepted.state != RUNNING)
                    || accepted.seq < 0
                    || accepted.seq > MAX_SEQ
                {
                    return Err(StateError("team-state.json has an invalid switch record"));
                }
                if let Some(reason) = &accepted.reason {
                    if reason.chars().count() > MAX_REASON_CHARS {
                        return Err(StateError("team-state.json has an oversized switch reason"));
                    }
                }
            }
            for key_b64 in rec.pinned_identities.values() {
                decode_verifying_key(key_b64)
                    .map_err(|_| StateError("team-state.json has an invalid pinned key"))?;
            }
            for member in rec.members.values() {
                if !is_valid_account(&member.account) || SpaceRole::parse(&member.role).is_none() {
                    return Err(StateError("team-state.json has an invalid roster member"));
                }
            }
        }
        Ok(())
    }
}

/// Loads and validates `team-state.json`. Returns `Ok(None)` if absent.
pub fn load(path: &Path) -> Result<Option<TeamState>> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(StateError("team-state.json could not be inspected")),
    };
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return Err(StateError(
            "team-state.json exceeds size limit or is not a file",
        ));
    }
    let bytes = std::fs::read(path).map_err(|_| StateError("team-state.json could not be read"))?;
    let state: TeamState = serde_json::from_slice(&bytes)
        .map_err(|_| StateError("team-state.json is malformed JSON"))?;
    state.validate()?;
    Ok(Some(state))
}

/// Atomically writes `team-state.json` (`temp` + `sync_all` + `rename`).
pub fn save(path: &Path, state: &TeamState) -> Result<()> {
    state.validate()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|_| StateError("team-state.json parent directory could not be created"))?;
    }
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|_| StateError("team-state.json could not be serialized"))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(StateError("team-state.json exceeds maximum size"));
    }
    let tmp = temp_sibling(path);
    {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|_| StateError("team-state.json temp file could not be opened"))?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| StateError("team-state.json temp file could not be written"))?;
    }
    std::fs::rename(&tmp, path)
        .map_err(|_| StateError("team-state.json could not be committed"))?;
    Ok(())
}

fn temp_sibling(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "team-state.json".into());
    name.push(format!(".tmp.{}", std::process::id()));
    path.with_file_name(name)
}

/// Computes the 64-character lowercase hex SHA-256 fingerprint of an Ed25519
/// verifying key.
pub fn verifying_key_fingerprint(key: &VerifyingKey) -> String {
    let digest = Sha256::digest(key.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Encodes an Ed25519 verifying key as standard base64.
pub fn encode_verifying_key(key: &VerifyingKey) -> String {
    STANDARD.encode(key.as_bytes())
}

/// Decodes a base64 Ed25519 verifying key.
pub fn decode_verifying_key(b64: &str) -> std::result::Result<VerifyingKey, String> {
    let bytes = STANDARD
        .decode(b64.trim())
        .map_err(|_| "invalid base64 public key".to_string())?;
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| "Ed25519 public key must be 32 bytes".to_string())?;
    VerifyingKey::from_bytes(&arr).map_err(|_| "invalid Ed25519 public key bytes".to_string())
}

/// Loads or creates this host's local Ed25519 signing identity keypair in
/// `<config_dir>/team-identity.key` with owner-only permissions (`0600` on Unix).
pub fn load_or_create_identity_key(config_dir: &Path) -> std::result::Result<SigningKey, String> {
    let key_path = config_dir.join(IDENTITY_KEY_FILE);
    if key_path.exists() {
        let raw = Zeroizing::new(
            std::fs::read_to_string(&key_path)
                .map_err(|e| format!("failed to read team identity key: {e}"))?,
        );
        let decoded = Zeroizing::new(
            STANDARD
                .decode(raw.trim())
                .map_err(|_| "team identity key is not valid base64".to_string())?,
        );
        let seed: [u8; 32] = decoded
            .as_slice()
            .try_into()
            .map_err(|_| "team identity key must be 32 bytes".to_string())?;
        return Ok(SigningKey::from_bytes(&seed));
    }

    std::fs::create_dir_all(config_dir)
        .map_err(|e| format!("failed to create config dir for team identity key: {e}"))?;
    let mut seed = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *seed).map_err(|e| format!("OS CSPRNG unavailable: {e}"))?;
    let signing_key = SigningKey::from_bytes(&seed);
    let encoded = Zeroizing::new(STANDARD.encode(signing_key.to_bytes()));

    let tmp = key_path.with_extension(format!("key.tmp.{}", std::process::id()));
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp)
            .map_err(|e| format!("failed to create temp team identity key: {e}"))?;
        file.write_all(encoded.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|e| format!("failed to write team identity key: {e}"))?;
    }
    std::fs::rename(&tmp, &key_path)
        .map_err(|e| format!("failed to persist team identity key: {e}"))?;
    Ok(signing_key)
}

/// Generates a URL-safe random token of `num_bytes` encoded as lowercase hex.
pub fn random_hex(num_bytes: usize) -> std::result::Result<String, String> {
    let mut buf = vec![0u8; num_bytes];
    getrandom::fill(&mut buf).map_err(|e| format!("OS CSPRNG unavailable: {e}"))?;
    let mut out = String::with_capacity(num_bytes * 2);
    for b in buf {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

/// Current Unix timestamp in seconds.
pub fn unix_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Current UTC RFC-3339 timestamp string (`YYYY-MM-DDTHH:MM:SSZ`) without extra crates.
pub fn iso_now_utc() -> String {
    format_unix_rfc3339(unix_now_secs())
}

/// Formats Unix seconds as UTC `YYYY-MM-DDTHH:MM:SSZ`.
pub fn format_unix_rfc3339(secs: i64) -> String {
    let secs = secs.max(0);
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Howard Hinnant's civil-from-days algorithm (UTC proleptic Gregorian calendar).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}
