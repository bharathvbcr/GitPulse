//! Headless Linux / Unix credential provider backed by a one-shot inherited
//! file descriptor (`WAYLODE_CREDENTIAL_FD`) or strictly validated sealed
//! files / directories (`WAYLODE_TRUST_ANCHOR_FILE`, `WAYLODE_TRUST_ANCHOR_DIR`,
//! `WAYLODE_CREDENTIALS_FILE`, `WAYLODE_CLAUDE_KEY_FILE`,
//! `WAYLODE_FORGE_CREDENTIALS_FILE`).
//!
//! # Security properties
//! - Never invokes desktop keyrings (`secret-tool` / D-Bus) or macOS Keychain.
//! - One-shot FD claiming immediately removes `WAYLODE_CREDENTIAL_FD` from the
//!   process environment and closes the descriptor after reading, matching
//!   `Manvi/manvi/credentials/fdsource.go`, so child processes can never
//!   inherit the descriptor or payload.
//! - Sealed files are opened with `O_NOFOLLOW`, rejecting symlinks, non-regular
//!   files, and any group/world/execute/special permission bits.
//! - Relay trust anchor files additionally enforce the same-UID agent
//!   invariant (`remote/revocations.rs`): they must be read-only (`0400`) and
//!   either root-owned (`uid == 0`) or on a read-only mount (`ST_RDONLY`, e.g.
//!   systemd `LoadCredential`). Same-UID agent-writable files (`0600` or
//!   writable-fs `0400`) are rejected fail-closed.
//! - Error messages never echo raw secret payloads.

#[cfg(feature = "remote-relay")]
use crate::remote::config::KeychainStatus;
#[cfg(feature = "remote-relay")]
use crate::remote::revocations::{
    HOST_ED25519_SEED_ACCOUNT, HOST_NOISE_X25519_ACCOUNT, IDENTITY_PUB_ACCOUNT,
};
use crate::secitem::GenericPasswords;
use base64::Engine;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use zeroize::{Zeroize, Zeroizing};

/// Non-secret env var naming the inherited file descriptor (>= 3) carrying a
/// one-shot JSON object of credentials.
pub const CREDENTIAL_FD_ENV: &str = "WAYLODE_CREDENTIAL_FD";
/// Sealed JSON file carrying the three 32-byte relay trust anchors.
pub const TRUST_ANCHOR_FILE_ENV: &str = "WAYLODE_TRUST_ANCHOR_FILE";
/// Sealed directory (e.g. systemd `LoadCredential`) carrying files named after
/// the three relay trust anchor accounts.
pub const TRUST_ANCHOR_DIR_ENV: &str = "WAYLODE_TRUST_ANCHOR_DIR";
/// Sealed `0400`/`0600` JSON file carrying Claude and/or forge credentials.
pub const CREDENTIALS_FILE_ENV: &str = "WAYLODE_CREDENTIALS_FILE";
/// Optional dedicated `0400`/`0600` sealed JSON file for Claude credentials.
pub const CLAUDE_KEY_FILE_ENV: &str = "WAYLODE_CLAUDE_KEY_FILE";
/// Optional dedicated `0400`/`0600` sealed JSON file for forge credentials.
pub const FORGE_CREDENTIALS_FILE_ENV: &str = "WAYLODE_FORGE_CREDENTIALS_FILE";

/// Maximum payload size read from an inherited FD or sealed credential file.
pub const MAX_CREDENTIAL_PAYLOAD_BYTES: usize = 16 * 1024;

/// Actionable remediation hint surfaced when headless trust anchors are absent.
pub const TRUST_ANCHOR_REMEDIATION_HINT: &str = "Provision trust anchors via inherited WAYLODE_CREDENTIAL_FD or a root-owned 0400 WAYLODE_TRUST_ANCHOR_FILE / WAYLODE_TRUST_ANCHOR_DIR (e.g. systemd LoadCredential).";

/// Validation policy for sealed credential files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealedFilePolicy {
    /// Relay trust anchors: must be `0400` and NOT writable by the agent UID
    /// (root-owned `uid == 0`, or on a read-only mount `ST_RDONLY`).
    RelayTrustAnchor,
    /// User-scoped credentials (Claude API key, setup-token, forge tokens):
    /// must be `0400` or `0600` and owned by the current UID or root (`0`).
    UserCredential,
}

static FD_SECRETS: OnceLock<RwLock<HashMap<String, Zeroizing<String>>>> = OnceLock::new();

fn fd_store() -> &'static RwLock<HashMap<String, Zeroizing<String>>> {
    FD_SECRETS.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Claims credentials from the inherited file descriptor named by
/// [`CREDENTIAL_FD_ENV`] (`WAYLODE_CREDENTIAL_FD`), if set.
///
/// Immediately unsets [`CREDENTIAL_FD_ENV`] and closes the descriptor after
/// reading so child processes cannot inherit the FD or its payload.
/// Returns `Ok(true)` if an FD was claimed, `Ok(false)` if unset, or `Err`
/// (fail-closed, without echoing secret material) if the FD or payload was invalid.
pub fn claim_fd() -> Result<bool, String> {
    let raw = match std::env::var(CREDENTIAL_FD_ENV) {
        Ok(v) => v,
        Err(std::env::VarError::NotPresent) => return Ok(false),
        Err(std::env::VarError::NotUnicode(_)) => {
            std::env::remove_var(CREDENTIAL_FD_ENV);
            return Err(format!(
                "credential fd: {CREDENTIAL_FD_ENV} is not valid UTF-8"
            ));
        }
    };
    // Always remove the variable before parsing/reading so no child inherits it.
    std::env::remove_var(CREDENTIAL_FD_ENV);

    let fd = parse_fd_number(&raw)?;
    let payload = read_raw_fd(fd)?;
    let parsed = parse_json_secret_map(&payload, "credential fd")?;

    let mut guard = fd_store()
        .write()
        .map_err(|_| "credential fd: internal lock poisoned".to_string())?;
    *guard = parsed;
    Ok(true)
}

/// Returns true if [`claim_fd`] has populated at least one secret in memory.
pub fn has_claimed_fd_secrets() -> bool {
    fd_store().read().map(|g| !g.is_empty()).unwrap_or(false)
}

fn get_fd_secret(key: &str) -> Option<Zeroizing<String>> {
    fd_store().read().ok()?.get(key).cloned()
}

fn parse_fd_number(raw: &str) -> Result<i32, String> {
    if raw.is_empty() || raw.len() > 9 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "credential fd: {CREDENTIAL_FD_ENV} is not a descriptor number"
        ));
    }
    let fd: i32 = raw
        .parse()
        .map_err(|_| format!("credential fd: {CREDENTIAL_FD_ENV} is not a descriptor number"))?;
    if fd < 3 {
        return Err(format!(
            "credential fd: {CREDENTIAL_FD_ENV} must name a descriptor of 3 or more"
        ));
    }
    Ok(fd)
}

#[cfg(unix)]
fn read_raw_fd(fd: i32) -> Result<Zeroizing<Vec<u8>>, String> {
    use std::os::unix::io::FromRawFd;
    // SAFETY: `fd` was validated as >= 3 and passed explicitly via
    // `WAYLODE_CREDENTIAL_FD` as a one-shot inherited descriptor owned by this
    // process. `File` closes `fd` on drop.
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    let mut buf = Zeroizing::new(Vec::new());
    let mut limited = file.take((MAX_CREDENTIAL_PAYLOAD_BYTES + 1) as u64);
    limited
        .read_to_end(&mut buf)
        .map_err(|_| "credential fd: descriptor could not be read".to_string())?;
    if buf.len() > MAX_CREDENTIAL_PAYLOAD_BYTES {
        return Err(format!(
            "credential fd: payload is larger than {MAX_CREDENTIAL_PAYLOAD_BYTES} bytes"
        ));
    }
    Ok(buf)
}

#[cfg(not(unix))]
fn read_raw_fd(_fd: i32) -> Result<Zeroizing<Vec<u8>>, String> {
    Err("credential fd: inherited file descriptors are supported only on Unix".to_string())
}

fn parse_json_secret_map(
    bytes: &[u8],
    source: &str,
) -> Result<HashMap<String, Zeroizing<String>>, String> {
    let val: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|_| format!("{source}: payload is not valid JSON"))?;
    let Some(obj) = val.as_object() else {
        return Err(format!(
            "{source}: payload must be a JSON object of strings"
        ));
    };
    if obj.is_empty() {
        return Err(format!("{source}: payload contains no credentials"));
    }
    let mut out = HashMap::with_capacity(obj.len());
    for (k, v) in obj {
        let Some(s) = v.as_str() else {
            return Err(format!(
                "{source}: all credential values must be JSON strings"
            ));
        };
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(format!("{source}: payload contains an empty credential"));
        }
        out.insert(k.clone(), Zeroizing::new(trimmed.to_string()));
    }
    Ok(out)
}

/// Validates file ownership, mode, type, and read-only mount status against
/// [`SealedFilePolicy`]. Pure helper so every security invariant is unit-tested
/// deterministically regardless of the test runner's UID.
pub fn validate_sealed_metadata(
    uid: u32,
    mode: u32,
    is_regular_file: bool,
    fs_readonly: bool,
    current_euid: u32,
    policy: SealedFilePolicy,
) -> Result<(), String> {
    if !is_regular_file {
        return Err("sealed credential path must be a regular file".to_string());
    }
    let perm = mode & 0o7777;
    if (perm & 0o7077) != 0 {
        return Err(format!(
            "sealed credential file has unsafe permissions {perm:04o}; group/world/special bits are forbidden (require 0400 or 0600)"
        ));
    }
    if perm != 0o400 && perm != 0o600 {
        return Err(format!(
            "sealed credential file has unsupported mode {perm:04o}; require 0400 or 0600"
        ));
    }
    if uid != 0 && uid != current_euid {
        return Err(
            "sealed credential file owner does not match root or the current user".to_string(),
        );
    }
    if policy == SealedFilePolicy::RelayTrustAnchor {
        if perm != 0o400 {
            return Err(format!(
                "relay trust anchor file must be read-only (0400); refusing agent-writable mode {perm:04o}"
            ));
        }
        if uid != 0 && !fs_readonly {
            return Err(
                "relay trust anchor file is owned by the same UID as agent processes on a writable filesystem; must be root-owned 0400 or on a read-only credential mount (e.g. systemd LoadCredential)".to_string(),
            );
        }
    }
    Ok(())
}

#[cfg(unix)]
fn is_fd_on_readonly_mount(fd: std::os::unix::io::RawFd) -> bool {
    // SAFETY: `st` is zero-initialized and `fstatvfs` writes into it for valid `fd`.
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::fstatvfs(fd, &mut st) == 0 {
            (st.f_flag & libc::ST_RDONLY) != 0
        } else {
            false
        }
    }
}

#[cfg(unix)]
pub fn read_sealed_file(
    path: &Path,
    policy: SealedFilePolicy,
) -> Result<Zeroizing<Vec<u8>>, String> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::os::unix::io::AsRawFd;

    let lmeta = std::fs::symlink_metadata(path).map_err(|e| {
        format!(
            "sealed credential file '{}' is unreadable: {}",
            path.display(),
            e.kind()
        )
    })?;
    if lmeta.file_type().is_symlink() {
        return Err("sealed credential file must not be a symlink".to_string());
    }
    if !lmeta.file_type().is_file() {
        return Err("sealed credential path must be a regular file".to_string());
    }

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| {
            if e.raw_os_error() == Some(libc::ELOOP) {
                "sealed credential file must not be a symlink".to_string()
            } else {
                format!(
                    "sealed credential file '{}' could not be opened: {}",
                    path.display(),
                    e.kind()
                )
            }
        })?;

    let fmeta = file
        .metadata()
        .map_err(|_| "sealed credential file metadata could not be inspected".to_string())?;
    let current_euid = unsafe { libc::geteuid() };
    let fs_readonly = is_fd_on_readonly_mount(file.as_raw_fd());
    validate_sealed_metadata(
        fmeta.uid(),
        fmeta.mode(),
        fmeta.file_type().is_file(),
        fs_readonly,
        current_euid,
        policy,
    )?;

    let mut buf = Zeroizing::new(Vec::new());
    let mut limited = file.take((MAX_CREDENTIAL_PAYLOAD_BYTES + 1) as u64);
    limited
        .read_to_end(&mut buf)
        .map_err(|_| "sealed credential file could not be read".to_string())?;
    if buf.len() > MAX_CREDENTIAL_PAYLOAD_BYTES {
        return Err(format!(
            "sealed credential file exceeds maximum size of {MAX_CREDENTIAL_PAYLOAD_BYTES} bytes"
        ));
    }
    Ok(buf)
}

#[cfg(not(unix))]
pub fn read_sealed_file(
    _path: &Path,
    _policy: SealedFilePolicy,
) -> Result<Zeroizing<Vec<u8>>, String> {
    Err("sealed credential files are supported only on Unix".to_string())
}

fn non_empty_env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).and_then(|v| {
        if v.is_empty() {
            None
        } else {
            Some(PathBuf::from(v))
        }
    })
}

fn decode_hex_32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = hex_nibble(bytes[2 * i])?;
        let lo = hex_nibble(bytes[2 * i + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_anchor_material_32(raw: &str, account: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    let trimmed = raw.trim();
    if let Some(arr) = decode_hex_32(trimmed) {
        return Ok(Zeroizing::new(arr));
    }
    if let Ok(mut decoded) = base64::engine::general_purpose::STANDARD.decode(trimmed) {
        if decoded.len() == 32 {
            let mut arr = Zeroizing::new([0u8; 32]);
            arr.copy_from_slice(&decoded);
            decoded.zeroize();
            return Ok(arr);
        }
        decoded.zeroize();
    }
    Err(format!(
        "trust anchor '{account}' has invalid 32-byte key encoding (expected 64-char hex or base64)"
    ))
}

fn decode_anchor_bytes_or_text(bytes: &[u8], account: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    if bytes.len() == 32 {
        let mut arr = Zeroizing::new([0u8; 32]);
        arr.copy_from_slice(bytes);
        return Ok(arr);
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| format!("trust anchor '{account}' is not valid 32-byte binary or UTF-8"))?;
    decode_anchor_material_32(text, account)
}

/// Returns true if any headless trust anchor source (claimed FD containing a
/// trust anchor, `WAYLODE_TRUST_ANCHOR_FILE`, or `WAYLODE_TRUST_ANCHOR_DIR`)
/// is configured.
#[cfg(feature = "remote-relay")]
pub fn is_trust_anchor_configured() -> bool {
    if get_fd_secret(IDENTITY_PUB_ACCOUNT).is_some()
        || get_fd_secret(HOST_ED25519_SEED_ACCOUNT).is_some()
        || get_fd_secret(HOST_NOISE_X25519_ACCOUNT).is_some()
    {
        return true;
    }
    non_empty_env_path(TRUST_ANCHOR_FILE_ENV).is_some()
        || non_empty_env_path(TRUST_ANCHOR_DIR_ENV).is_some()
}

/// Reads a single 32-byte relay trust anchor (`account`) from the claimed FD,
/// `WAYLODE_TRUST_ANCHOR_FILE`, or `WAYLODE_TRUST_ANCHOR_DIR`.
pub fn read_trust_anchor_32(account: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    if let Some(secret) = get_fd_secret(account) {
        return decode_anchor_material_32(&secret, account);
    }
    if let Some(path) = non_empty_env_path(TRUST_ANCHOR_FILE_ENV) {
        let bytes = read_sealed_file(&path, SealedFilePolicy::RelayTrustAnchor)?;
        let map = parse_json_secret_map(&bytes, TRUST_ANCHOR_FILE_ENV)?;
        let secret = map.get(account).ok_or_else(|| {
            format!("trust anchor '{account}' is missing from {TRUST_ANCHOR_FILE_ENV}")
        })?;
        return decode_anchor_material_32(secret, account);
    }
    if let Some(dir) = non_empty_env_path(TRUST_ANCHOR_DIR_ENV) {
        let dir_meta = std::fs::symlink_metadata(&dir)
            .map_err(|e| format!("{TRUST_ANCHOR_DIR_ENV} is unreadable: {}", e.kind()))?;
        if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
            return Err(format!(
                "{TRUST_ANCHOR_DIR_ENV} must be a real directory (symlinks are forbidden)"
            ));
        }
        let file_path = dir.join(account);
        let bytes = read_sealed_file(&file_path, SealedFilePolicy::RelayTrustAnchor)?;
        return decode_anchor_bytes_or_text(&bytes, account);
    }
    Err(format!(
        "OS Secret Service trust anchor is not provisioned on this platform. {TRUST_ANCHOR_REMEDIATION_HINT}"
    ))
}

/// Non-blocking probe for headless trust anchor readiness on non-macOS Unix.
#[cfg(feature = "remote-relay")]
pub fn probe_trust_anchor_status(access_group: &str) -> KeychainStatus {
    if !is_trust_anchor_configured() {
        return KeychainStatus::Unavailable {
            reason: format!(
                "OS Secret Service trust anchor is not provisioned on this platform. {TRUST_ANCHOR_REMEDIATION_HINT}"
            ),
        };
    }
    for account in [
        IDENTITY_PUB_ACCOUNT,
        HOST_ED25519_SEED_ACCOUNT,
        HOST_NOISE_X25519_ACCOUNT,
    ] {
        if let Err(err) = read_trust_anchor_32(account) {
            return KeychainStatus::Unavailable { reason: err };
        }
    }
    KeychainStatus::Unlocked {
        access_group: access_group.to_string(),
    }
}

fn read_user_credential_map(
    var: &str,
) -> Result<Option<HashMap<String, Zeroizing<String>>>, String> {
    let Some(path) = non_empty_env_path(var) else {
        return Ok(None);
    };
    let bytes = read_sealed_file(&path, SealedFilePolicy::UserCredential)?;
    let map = parse_json_secret_map(&bytes, var)?;
    Ok(Some(map))
}

fn claude_candidate_keys(service: &str) -> Vec<String> {
    if service == crate::harness::claude_key::SERVICE {
        return vec![
            crate::harness::claude_key::CLAUDE_KEY_ENV.to_string(),
            service.to_string(),
            "claude-api-key".to_string(),
        ];
    }
    const SETUP_PREFIX: &str = "dev.vbcr.waylode.claude-setup-token.app";
    if service == SETUP_PREFIX {
        return vec![
            crate::harness::claude_key::SETUP_TOKEN_ENV.to_string(),
            service.to_string(),
            "claude-setup-token".to_string(),
        ];
    }
    if let Some(name) = service.strip_prefix(&format!("{SETUP_PREFIX}.")) {
        return vec![
            format!("{}.{name}", crate::harness::claude_key::SETUP_TOKEN_ENV),
            service.to_string(),
        ];
    }
    vec![service.to_string()]
}

/// Returns true if a valid headless Claude credential source (claimed FD or
/// validated `WAYLODE_CLAUDE_KEY_FILE` / `WAYLODE_CREDENTIALS_FILE`) is
/// provisioned for this process.
pub fn has_headless_claude_source() -> bool {
    if let Ok(guard) = fd_store().read() {
        if guard.keys().any(|k| {
            k == crate::harness::claude_key::CLAUDE_KEY_ENV
                || k == crate::harness::claude_key::SERVICE
                || k == "claude-api-key"
                || k == crate::harness::claude_key::SETUP_TOKEN_ENV
                || k.starts_with(&format!("{}.", crate::harness::claude_key::SETUP_TOKEN_ENV))
                || k.starts_with("dev.vbcr.waylode.claude-setup-token.app")
                || k == "claude-setup-token"
        }) {
            return true;
        }
    }
    for var in [CLAUDE_KEY_FILE_ENV, CREDENTIALS_FILE_ENV] {
        if let Ok(Some(_)) = read_user_credential_map(var) {
            return true;
        }
    }
    false
}

/// Read-only [`GenericPasswords`] backend backed by the claimed headless FD
/// and validated `0400`/`0600` sealed keyfile (`WAYLODE_CLAUDE_KEY_FILE` /
/// `WAYLODE_CREDENTIALS_FILE`).
#[derive(Debug, Default)]
pub(crate) struct HeadlessGenericPasswords;

impl GenericPasswords for HeadlessGenericPasswords {
    fn read(&self, service: &str, _account: &str) -> Result<Option<Vec<u8>>, String> {
        let keys = claude_candidate_keys(service);
        for key in &keys {
            if let Some(secret) = get_fd_secret(key) {
                return Ok(Some(secret.as_bytes().to_vec()));
            }
        }
        for var in [CLAUDE_KEY_FILE_ENV, CREDENTIALS_FILE_ENV] {
            if let Some(map) = read_user_credential_map(var)? {
                for key in &keys {
                    if let Some(secret) = map.get(key) {
                        return Ok(Some(secret.as_bytes().to_vec()));
                    }
                }
            }
        }
        Ok(None)
    }

    fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
        self.read(service, account).map(|v| v.is_some())
    }

    fn add(&self, _service: &str, _account: &str, _secret: &[u8]) -> Result<(), String> {
        Err("Headless credential sources are read-only; update the provisioned FD or sealed keyfile via your supervisor.".to_string())
    }

    fn delete(&self, _service: &str, _account: &str) -> Result<(), String> {
        Err("Headless credential sources are read-only; update the provisioned FD or sealed keyfile via your supervisor.".to_string())
    }
}

/// Reads a forge/tracker token for `(service, account)` from the claimed
/// headless FD or validated `0400`/`0600` sealed keyfile
/// (`WAYLODE_FORGE_CREDENTIALS_FILE` / `WAYLODE_CREDENTIALS_FILE`).
///
/// Fails closed with `Err` if a sealed file env var is configured with invalid
/// permissions or is a symlink. Returns `Ok(None)` when absent so callers can
/// fall back to `secret-tool` or environment variables.
pub fn read_forge_token(service: &str, account: &str) -> Result<Option<Zeroizing<String>>, String> {
    let keys = [
        format!("{service}:{account}"),
        format!("{service}/{account}"),
        format!("forge:{service}:{account}"),
    ];
    for key in &keys {
        if let Some(secret) = get_fd_secret(key) {
            return Ok(Some(secret));
        }
    }
    for var in [FORGE_CREDENTIALS_FILE_ENV, CREDENTIALS_FILE_ENV] {
        if let Some(map) = read_user_credential_map(var)? {
            for key in &keys {
                if let Some(secret) = map.get(key) {
                    return Ok(Some(secret.clone()));
                }
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
pub(crate) fn reset_fd_secrets_for_test() {
    if let Ok(mut guard) = fd_store().write() {
        guard.clear();
    }
}

#[cfg(test)]
pub(crate) fn seed_fd_secrets_for_test(entries: &[(&str, &str)]) {
    if let Ok(mut guard) = fd_store().write() {
        guard.clear();
        for (k, v) in entries {
            guard.insert((*k).to_string(), Zeroizing::new((*v).to_string()));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::io::FromRawFd;

    #[test]
    fn sealed_metadata_enforces_mode_owner_and_relay_same_uid_invariant() {
        let euid = 1001;
        // Root-owned 0400 is valid for both relay trust anchors and user creds.
        assert!(validate_sealed_metadata(
            0,
            0o100400,
            true,
            false,
            euid,
            SealedFilePolicy::RelayTrustAnchor
        )
        .is_ok());
        assert!(validate_sealed_metadata(
            0,
            0o100400,
            true,
            false,
            euid,
            SealedFilePolicy::UserCredential
        )
        .is_ok());

        // Same-UID 0400 on a read-only mount (systemd LoadCredential) is valid for relay trust anchors.
        assert!(validate_sealed_metadata(
            euid,
            0o100400,
            true,
            true,
            euid,
            SealedFilePolicy::RelayTrustAnchor
        )
        .is_ok());

        // Same-UID 0400 on a writable filesystem MUST be rejected for relay trust anchors.
        let err = validate_sealed_metadata(
            euid,
            0o100400,
            true,
            false,
            euid,
            SealedFilePolicy::RelayTrustAnchor,
        )
        .unwrap_err();
        assert!(err.contains("same UID"), "{err}");

        // Same-UID 0600 MUST be rejected for relay trust anchors, accepted for user creds.
        assert!(validate_sealed_metadata(
            euid,
            0o100600,
            true,
            false,
            euid,
            SealedFilePolicy::RelayTrustAnchor
        )
        .is_err());
        assert!(validate_sealed_metadata(
            euid,
            0o100600,
            true,
            false,
            euid,
            SealedFilePolicy::UserCredential
        )
        .is_ok());

        // World/group-readable modes MUST be rejected for both policies.
        for bad_mode in [0o100644, 0o100640, 0o100444, 0o100440, 0o100700, 0o104400] {
            assert!(
                validate_sealed_metadata(
                    0,
                    bad_mode,
                    true,
                    true,
                    euid,
                    SealedFilePolicy::RelayTrustAnchor
                )
                .is_err(),
                "mode {bad_mode:o} should be rejected for relay"
            );
            assert!(
                validate_sealed_metadata(
                    euid,
                    bad_mode,
                    true,
                    false,
                    euid,
                    SealedFilePolicy::UserCredential
                )
                .is_err(),
                "mode {bad_mode:o} should be rejected for user"
            );
        }

        // Different non-root owner MUST be rejected.
        assert!(validate_sealed_metadata(
            2002,
            0o100400,
            true,
            true,
            euid,
            SealedFilePolicy::UserCredential
        )
        .is_err());
    }

    #[test]
    fn read_sealed_file_rejects_symlinks_and_world_readable_files() {
        let dir = tempfile::TempDir::new().unwrap();
        let real = dir.path().join("creds.json");
        std::fs::write(
            &real,
            r#"{"ANTHROPIC_API_KEY":"sk-ant-test-key-1234567890"}"#,
        )
        .unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o644)).unwrap();

        let err = read_sealed_file(&real, SealedFilePolicy::UserCredential).unwrap_err();
        assert!(err.contains("0644"), "{err}");

        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(read_sealed_file(&real, SealedFilePolicy::UserCredential).is_ok());
        // Same-UID 0600 must be rejected for RelayTrustAnchor.
        assert!(read_sealed_file(&real, SealedFilePolicy::RelayTrustAnchor).is_err());

        // Symlink to a valid 0600 file must be rejected.
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let err = read_sealed_file(&link, SealedFilePolicy::UserCredential).unwrap_err();
        assert!(err.contains("symlink"), "{err}");
    }

    #[test]
    fn claim_fd_reads_once_closes_descriptor_and_unsets_env() {
        let _guard = crate::test_support::env::env_serial();
        reset_fd_secrets_for_test();

        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let read_fd = fds[0];
        let write_fd = fds[1];

        let payload = {
            #[cfg(feature = "remote-relay")]
            {
                let anchor_hex = "11".repeat(32);
                format!(
                    r#"{{"{}":"{}","{}":"{}","{}":"{}","ANTHROPIC_API_KEY":"sk-ant-fd-test-key-0123456789","github:octocat":"tok-fake-forge-value-12345"}}"#,
                    IDENTITY_PUB_ACCOUNT,
                    anchor_hex,
                    HOST_ED25519_SEED_ACCOUNT,
                    "22".repeat(32),
                    HOST_NOISE_X25519_ACCOUNT,
                    "33".repeat(32),
                )
            }
            #[cfg(not(feature = "remote-relay"))]
            {
                r#"{"ANTHROPIC_API_KEY":"sk-ant-fd-test-key-0123456789","github:octocat":"tok-fake-forge-value-12345"}"#
                    .to_string()
            }
        };
        {
            let mut writer = unsafe { std::fs::File::from_raw_fd(write_fd) };
            writer.write_all(payload.as_bytes()).unwrap();
        }

        std::env::set_var(CREDENTIAL_FD_ENV, read_fd.to_string());
        let claimed = claim_fd().expect("claim_fd should succeed");
        assert!(claimed);
        assert!(
            std::env::var_os(CREDENTIAL_FD_ENV).is_none(),
            "WAYLODE_CREDENTIAL_FD must be unset immediately after claim"
        );
        // Verify the descriptor was closed (EBADF on fcntl F_GETFD).
        let rc = unsafe { libc::fcntl(read_fd, libc::F_GETFD) };
        assert_eq!(rc, -1, "credential FD must be closed after claim");

        // Verify trust anchors, Claude key, and forge token are readable.
        #[cfg(feature = "remote-relay")]
        {
            assert_eq!(
                *read_trust_anchor_32(IDENTITY_PUB_ACCOUNT).unwrap(),
                [0x11; 32]
            );
            assert_eq!(
                *read_trust_anchor_32(HOST_ED25519_SEED_ACCOUNT).unwrap(),
                [0x22; 32]
            );
            assert_eq!(
                *read_trust_anchor_32(HOST_NOISE_X25519_ACCOUNT).unwrap(),
                [0x33; 32]
            );
            assert!(matches!(
                probe_trust_anchor_status("test-group"),
                KeychainStatus::Unlocked { .. }
            ));
        }
        assert_eq!(
            read_forge_token("github", "octocat")
                .unwrap()
                .map(|s| s.to_string()),
            Some("tok-fake-forge-value-12345".to_string())
        );

        reset_fd_secrets_for_test();
    }

    #[test]
    fn claim_fd_error_never_echoes_secret_payload() {
        let _guard = crate::test_support::env::env_serial();
        reset_fd_secrets_for_test();

        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let sentinel = "sk-ant-super-secret-do-not-leak-99999";
        {
            let mut writer = unsafe { std::fs::File::from_raw_fd(fds[1]) };
            writer
                .write_all(format!("not-json-{sentinel}").as_bytes())
                .unwrap();
        }
        std::env::set_var(CREDENTIAL_FD_ENV, fds[0].to_string());
        let err = claim_fd().unwrap_err();
        assert!(!err.contains(sentinel), "error leaked payload: {err}");
        assert!(std::env::var_os(CREDENTIAL_FD_ENV).is_none());
    }
}
