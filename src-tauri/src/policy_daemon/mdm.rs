//! OS-managed, root-owned MDM policy profile and pinned verifying key loader.

use crate::remote::config::OrgPolicyBundle;
use base64::Engine as _;
use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};

/// File name for pinned Ed25519 verifying keys in the MDM policy directory.
pub const PINNED_KEYS_FILE: &str = "pinned-keys.json";
/// File name for the signed `OrgPolicyBundle` in the MDM policy directory.
pub const ORG_POLICY_BUNDLE_FILE: &str = "org-policy-bundle.json";
/// Optional file name for out-of-band bundle/key revocations in the MDM policy directory.
pub const REVOCATIONS_FILE: &str = "revocations.json";

/// Maximum size for `pinned-keys.json` or `revocations.json`.
const MAX_KEY_FILE_BYTES: u64 = 64 * 1024;
/// Maximum size for `org-policy-bundle.json`.
const MAX_BUNDLE_FILE_BYTES: u64 = 256 * 1024;

#[cfg(target_os = "macos")]
pub const MACOS_MDM_PLIST_PATH: &str = "/Library/Managed Preferences/dev.vbcr.waylode.plist";

/// Default OS-managed, root-owned MDM policy directory.
pub fn default_mdm_policy_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        PathBuf::from("/Library/Managed Preferences/dev.vbcr.waylode")
    }
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        base.join("GitPulse").join("policy")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        PathBuf::from("/etc/gitpulse/policy")
    }
}

/// Default root-owned state directory for anti-rollback state and the policy daemon lock.
pub fn default_policy_state_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        PathBuf::from("/Library/Application Support/Waylode/policy-state")
    }
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        base.join("GitPulse").join("policy-state")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        PathBuf::from("/var/lib/gitpulse/policy")
    }
}

/// Default local IPC socket path for `wayloded --policy-daemon`.
pub fn default_policy_socket_path() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        PathBuf::from("/var/run/waylode-policy.sock")
    }
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        base.join("GitPulse").join("policy.sock")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        PathBuf::from("/run/gitpulse/policy.sock")
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Default)]
struct TestMdmOverride {
    mdm_dir: Option<PathBuf>,
    socket_path: Option<PathBuf>,
    force_enrolled: Option<bool>,
}

#[cfg(test)]
thread_local! {
    static TEST_MDM_OVERRIDE: std::cell::RefCell<Option<TestMdmOverride>> = const { std::cell::RefCell::new(None) };
}

/// Thread-isolated test helper for configuring MDM enrollment and policy daemon
/// socket path without mutating process-global environment variables.
#[cfg(test)]
pub fn with_test_mdm_context<R>(
    mdm_dir: Option<PathBuf>,
    socket_path: Option<PathBuf>,
    force_enrolled: Option<bool>,
    f: impl FnOnce() -> R,
) -> R {
    struct Guard(Option<TestMdmOverride>);
    impl Drop for Guard {
        fn drop(&mut self) {
            TEST_MDM_OVERRIDE.with(|cell| {
                *cell.borrow_mut() = self.0.take();
            });
        }
    }
    let prev = TEST_MDM_OVERRIDE.with(|cell| {
        cell.replace(Some(TestMdmOverride {
            mdm_dir,
            socket_path,
            force_enrolled,
        }))
    });
    let _guard = Guard(prev);
    f()
}

/// Effective MDM policy directory (uses test override in `#[cfg(test)]` only).
pub fn effective_mdm_policy_dir() -> PathBuf {
    #[cfg(test)]
    {
        if let Some(dir) =
            TEST_MDM_OVERRIDE.with(|cell| cell.borrow().as_ref().and_then(|o| o.mdm_dir.clone()))
        {
            return dir;
        }
    }
    default_mdm_policy_dir()
}

/// Effective policy daemon socket path (uses test override in `#[cfg(test)]` only).
pub fn effective_policy_socket_path() -> PathBuf {
    #[cfg(test)]
    {
        if let Some(sock) = TEST_MDM_OVERRIDE
            .with(|cell| cell.borrow().as_ref().and_then(|o| o.socket_path.clone()))
        {
            return sock;
        }
    }
    default_policy_socket_path()
}

/// Returns `true` when an OS MDM policy profile is detected on this workstation.
///
/// Detection is intentionally conservative: if the OS MDM policy directory (or
/// macOS managed preferences plist) exists, this returns `true` even if the
/// bundle inside is missing, corrupted, expired, or revoked so hooks fail closed.
pub fn is_mdm_enrolled() -> bool {
    #[cfg(test)]
    {
        if let Some(forced) =
            TEST_MDM_OVERRIDE.with(|cell| cell.borrow().as_ref().and_then(|o| o.force_enrolled))
        {
            return forced;
        }
        if let Some(dir) =
            TEST_MDM_OVERRIDE.with(|cell| cell.borrow().as_ref().and_then(|o| o.mdm_dir.clone()))
        {
            return is_mdm_enrolled_in(&dir);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if std::fs::symlink_metadata(MACOS_MDM_PLIST_PATH).is_ok() {
            return true;
        }
    }
    is_mdm_enrolled_in(&default_mdm_policy_dir())
}

/// Checks whether an MDM policy profile exists at `mdm_dir`.
pub fn is_mdm_enrolled_in(mdm_dir: &Path) -> bool {
    match std::fs::symlink_metadata(mdm_dir) {
        Ok(meta) => meta.is_dir() || meta.is_file(),
        Err(_) => false,
    }
}

/// One pinned organization Ed25519 verifying key entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedOrgKeyEntry {
    pub key_id: String,
    /// 64-char hex or standard base64 encoding of the 32-byte Ed25519 public key.
    pub public_key: String,
    #[serde(default)]
    pub revoked: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PinnedKeysFile {
    #[serde(default)]
    keys: Vec<PinnedOrgKeyEntry>,
}

/// Optional out-of-band revocation manifest deployed alongside MDM policy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdmRevocationManifest {
    #[serde(default)]
    pub revoked_bundle_ids: Vec<String>,
    #[serde(default)]
    pub revoked_key_ids: Vec<String>,
}

/// Verified in-memory keyring of pinned organization Ed25519 verifying keys.
#[derive(Debug, Clone, Default)]
pub struct PinnedOrgKeySet {
    keys: BTreeMap<String, VerifyingKey>,
    revoked_key_ids: BTreeSet<String>,
}

impl PinnedOrgKeySet {
    pub fn from_entries(entries: &[PinnedOrgKeyEntry]) -> Result<Self, String> {
        let mut keys = BTreeMap::new();
        let mut revoked_key_ids = BTreeSet::new();
        for entry in entries {
            let key_id = entry.key_id.trim();
            if key_id.is_empty() || key_id.len() > 128 {
                return Err("pinned org key set contains an invalid key_id".into());
            }
            if entry.revoked {
                revoked_key_ids.insert(key_id.to_string());
                continue;
            }
            let vk = parse_ed25519_verifying_key(&entry.public_key)?;
            keys.insert(key_id.to_string(), vk);
        }
        Ok(Self {
            keys,
            revoked_key_ids,
        })
    }

    pub fn apply_revoked_keys(&mut self, revoked_key_ids: &[String]) {
        for key_id in revoked_key_ids {
            let trimmed = key_id.trim();
            if !trimmed.is_empty() {
                self.revoked_key_ids.insert(trimmed.to_string());
                self.keys.remove(trimmed);
            }
        }
    }

    pub fn key_for(&self, key_id: &str) -> Result<&VerifyingKey, String> {
        let trimmed = key_id.trim();
        if trimmed.is_empty() {
            return Err("enterprise policy bundle key_id is empty".into());
        }
        if self.revoked_key_ids.contains(trimmed) {
            return Err(format!(
                "enterprise policy bundle signing key '{trimmed}' is revoked"
            ));
        }
        self.keys.get(trimmed).ok_or_else(|| {
            format!(
                "enterprise policy bundle signing key '{trimmed}' is not in the pinned MDM key set"
            )
        })
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

/// Parses a 32-byte Ed25519 verifying key from 64-char hex or standard base64.
pub fn parse_ed25519_verifying_key(raw: &str) -> Result<VerifyingKey, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty org verifying key".into());
    }
    let bytes: [u8; 32] = if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut out = [0u8; 32];
        for i in 0..32 {
            out[i] = u8::from_str_radix(&trimmed[i * 2..i * 2 + 2], 16)
                .map_err(|e| format!("invalid hex byte at {i}: {e}"))?;
        }
        out
    } else {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(trimmed)
            .map_err(|e| {
                format!("org verifying key is neither 64-char hex nor valid base64: {e}")
            })?;
        decoded
            .try_into()
            .map_err(|_| "org verifying key must decode to exactly 32 bytes".to_string())?
    };
    VerifyingKey::from_bytes(&bytes).map_err(|e| format!("invalid Ed25519 verifying key: {e}"))
}

/// Verifies that `path` is not a symlink, is not group/world-writable on Unix,
/// and (when `require_root` is true on Unix) is owned by root (UID 0).
pub fn verify_trust_root_path(path: &Path, require_root: bool) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("cannot stat MDM trust-root path {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "refusing symlinked MDM trust-root path {}",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mode = meta.mode() & 0o777;
        if mode & 0o022 != 0 {
            return Err(format!(
                "refusing group- or world-writable MDM trust-root path {} (mode {:04o})",
                path.display(),
                mode
            ));
        }
        if require_root && meta.uid() != 0 {
            return Err(format!(
                "refusing non-root-owned MDM trust-root path {} (uid {}, expected 0)",
                path.display(),
                meta.uid()
            ));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = require_root;
    }
    Ok(())
}

/// Reads a bounded regular non-symlink file after verifying trust-root ownership
/// and permissions. Returns `Ok(None)` when the file does not exist.
pub fn read_trust_root_file_bounded(
    path: &Path,
    max_bytes: u64,
    require_root: bool,
) -> Result<Option<Vec<u8>>, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!("refusing symlinked MDM file {}", path.display()));
            }
            if !meta.file_type().is_file() {
                return Err(format!("MDM path {} is not a regular file", path.display()));
            }
            if meta.len() > max_bytes {
                return Err(format!(
                    "MDM file {} exceeds {} byte cap",
                    path.display(),
                    max_bytes
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("stat {}: {e}", path.display())),
    }
    verify_trust_root_path(path, require_root)?;

    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut buf = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    if buf.len() as u64 > max_bytes {
        return Err(format!(
            "MDM file {} exceeds {} byte cap",
            path.display(),
            max_bytes
        ));
    }
    Ok(Some(buf))
}

/// Loaded raw MDM policy artifacts from an OS-managed directory.
#[derive(Debug, Clone)]
pub struct LoadedMdmArtifacts {
    pub key_set: PinnedOrgKeySet,
    pub bundle: OrgPolicyBundle,
    pub bundle_sha256: String,
    pub revocations: MdmRevocationManifest,
}

/// Loads pinned verifying keys, optional revocations, and the signed
/// `OrgPolicyBundle` from `mdm_dir`.
pub fn load_mdm_artifacts_from_dir(
    mdm_dir: &Path,
    require_root: bool,
) -> Result<LoadedMdmArtifacts, String> {
    verify_trust_root_path(mdm_dir, require_root)?;

    let keys_path = mdm_dir.join(PINNED_KEYS_FILE);
    let keys_bytes = read_trust_root_file_bounded(&keys_path, MAX_KEY_FILE_BYTES, require_root)?
        .ok_or_else(|| {
            format!(
                "MDM pinned verifying keys file is missing at {}",
                keys_path.display()
            )
        })?;
    let parsed_keys: PinnedKeysFile = serde_json::from_slice(&keys_bytes)
        .map_err(|e| format!("invalid {}: {e}", keys_path.display()))?;
    let mut key_set = PinnedOrgKeySet::from_entries(&parsed_keys.keys)?;

    let revocations_path = mdm_dir.join(REVOCATIONS_FILE);
    let revocations =
        match read_trust_root_file_bounded(&revocations_path, MAX_KEY_FILE_BYTES, require_root)? {
            Some(bytes) => serde_json::from_slice::<MdmRevocationManifest>(&bytes)
                .map_err(|e| format!("invalid {}: {e}", revocations_path.display()))?,
            None => MdmRevocationManifest::default(),
        };
    key_set.apply_revoked_keys(&revocations.revoked_key_ids);
    if key_set.is_empty() {
        return Err("MDM pinned key set contains no active verifying keys".into());
    }

    let bundle_path = mdm_dir.join(ORG_POLICY_BUNDLE_FILE);
    let bundle_bytes =
        read_trust_root_file_bounded(&bundle_path, MAX_BUNDLE_FILE_BYTES, require_root)?
            .ok_or_else(|| {
                format!(
                    "MDM signed org policy bundle is missing at {}",
                    bundle_path.display()
                )
            })?;
    let bundle_sha256 = hex_encode(&Sha256::digest(&bundle_bytes));
    let bundle: OrgPolicyBundle = serde_json::from_slice(&bundle_bytes)
        .map_err(|e| format!("invalid {}: {e}", bundle_path.display()))?;

    Ok(LoadedMdmArtifacts {
        key_set,
        bundle,
        bundle_sha256,
        revocations,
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
