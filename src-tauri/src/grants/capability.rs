//! Local persistent scoped capability grants (`TTL + path-glob + argv-prefix`).
//!
//! Stored in `<repo>/.waylode/capability-grants.json` (separate from Manvi's
//! read-only `.devcouncil/harness-grants.json` ledger). Enforces automatic TTL
//! expiration, symlink-safe atomic persistence, shell-operator fail-closed
//! argv prefix matching, and strict exclusion of security-protected paths so a
//! wildcard `*` grant can never bypass `.git/hooks/*`, `.mcp.json`, or
//! `.claude/settings*.json`.

use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, SigningKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

const MAX_TTL_SECS: u64 = 7 * 86_400;
const CAPABILITY_GRANTS_ENVELOPE_VERSION: u32 = 1;
const CAPABILITY_GRANTS_SIGNING_DOMAIN: &[u8] = b"waylode:capability-grants:v1\0";
const CAPABILITY_GRANTS_KEY_FILENAME: &str = "capability-grants.key";
const CAPABILITY_GRANTS_EXCLUDE_PATTERN: &str = "/.waylode/capability-grants.json";
const CAPABILITY_GRANTS_EXCLUDE_QUERY: &str = ".waylode/capability-grants.json";
const MAX_SYMLINK_HOPS: usize = 40;

static GRANT_SEQ: AtomicU64 = AtomicU64::new(1);
static GRANTS_IO_LOCK: Mutex<()> = Mutex::new(());
static SIGNING_KEY_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CapabilityGrantsEnvelope {
    version: u32,
    repo_root: String,
    grants: Vec<CapabilityGrant>,
    sig_ed25519_b64: String,
}

/// Parameters for creating a local scoped capability grant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateGrantRequest {
    pub ttl_secs: u64,
    pub path_globs: Vec<String>,
    pub argv_prefixes: Vec<String>,
    pub reason: String,
    pub granted_by: Option<String>,
}

/// One persisted scoped capability grant.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CapabilityGrant {
    pub id: String,
    pub repo_path: String,
    pub granted_by: String,
    pub reason: String,
    pub path_globs: Vec<String>,
    pub argv_prefixes: Vec<String>,
    pub created_at_epoch_secs: u64,
    pub expires_at_epoch_secs: u64,
    pub created_at: String,
    pub expires_at: String,
    pub ttl_secs: u64,
}

/// Match details returned when an active grant covers an evaluated command/dir.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CapabilityGrantMatch {
    pub grant_id: String,
    pub granted_by: String,
    pub reason: String,
    pub matched_path_glob: Option<String>,
    pub matched_argv_prefix: Option<String>,
    pub expires_at_epoch_secs: u64,
    pub expires_at: String,
}

/// Location of Waylode's capability grants file inside a repository.
pub fn capability_grants_path(repo_root: &Path) -> PathBuf {
    repo_root.join(".waylode").join("capability-grants.json")
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Formats UTC epoch seconds as an ISO-8601 `YYYY-MM-DDTHH:MM:SSZ` timestamp.
pub fn epoch_secs_to_iso8601(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant civil-from-days conversion.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn validate_repo_root(repo_path: &str) -> Result<PathBuf, String> {
    crate::engine::git_cli::validate_repo_path(repo_path)
}

fn canonical_repo_root(repo_root: &Path) -> PathBuf {
    repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf())
}

fn envelope_signing_bytes(
    version: u32,
    repo_root: &str,
    grants: &[CapabilityGrant],
) -> Result<Vec<u8>, String> {
    let grants_json = serde_json::to_vec(grants)
        .map_err(|e| format!("failed to serialize capability grants for signing: {e}"))?;
    let mut hasher = Sha256::new();
    hasher.update(CAPABILITY_GRANTS_SIGNING_DOMAIN);
    hasher.update(version.to_be_bytes());
    hasher.update((repo_root.len() as u64).to_be_bytes());
    hasher.update(repo_root.as_bytes());
    hasher.update((grants_json.len() as u64).to_be_bytes());
    hasher.update(&grants_json);
    let mut out = Vec::with_capacity(CAPABILITY_GRANTS_SIGNING_DOMAIN.len() + 32);
    out.extend_from_slice(CAPABILITY_GRANTS_SIGNING_DOMAIN);
    out.extend_from_slice(&hasher.finalize());
    Ok(out)
}

fn host_signing_key_path() -> Result<PathBuf, String> {
    let config_dir = crate::tool_config::default_config_dir()
        .ok_or_else(|| "host capability-grant signing key directory is unavailable".to_string())?;
    Ok(config_dir.join(CAPABILITY_GRANTS_KEY_FILENAME))
}

fn read_signing_key_file(key_path: &Path) -> Result<SigningKey, String> {
    if let Some(parent) = key_path.parent() {
        if let Ok(meta) = std::fs::symlink_metadata(parent) {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(format!(
                    "refusing to read capability-grant signing key from unsafe directory {}",
                    parent.display()
                ));
            }
        }
    }
    let meta = std::fs::symlink_metadata(key_path).map_err(|e| {
        format!(
            "host capability-grant signing key is unavailable at {}: {e}",
            key_path.display()
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "refusing to read non-regular or symlinked capability-grant signing key {}",
            key_path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(format!(
                "refusing to use capability-grant signing key {} with overly broad permissions",
                key_path.display()
            ));
        }
    }
    let raw = Zeroizing::new(std::fs::read(key_path).map_err(|e| {
        format!(
            "failed to read host capability-grant signing key {}: {e}",
            key_path.display()
        )
    })?);
    let seed: Zeroizing<[u8; 32]> = Zeroizing::new(raw.as_slice().try_into().map_err(|_| {
        format!(
            "host capability-grant signing key {} has invalid length",
            key_path.display()
        )
    })?);
    Ok(SigningKey::from_bytes(&seed))
}

fn load_host_signing_key(create_if_missing: bool) -> Result<SigningKey, String> {
    let key_path = host_signing_key_path()?;
    load_host_signing_key_at(&key_path, create_if_missing)
}

fn load_host_signing_key_at(
    key_path: &Path,
    create_if_missing: bool,
) -> Result<SigningKey, String> {
    let _guard = SIGNING_KEY_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if std::fs::symlink_metadata(key_path).is_ok() {
        return read_signing_key_file(key_path);
    }
    if !create_if_missing {
        return Err(format!(
            "host capability-grant signing key is not initialized at {}",
            key_path.display()
        ));
    }

    let dir = key_path
        .parent()
        .ok_or_else(|| "host capability-grant signing key path has no parent".to_string())?;
    if let Ok(meta) = std::fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(format!(
                "refusing to create capability-grant signing key in unsafe directory {}",
                dir.display()
            ));
        }
    } else {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("failed to create signing key dir {}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
    }

    let mut seed = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *seed)
        .map_err(|e| format!("failed to generate capability-grant signing key: {e}"))?;

    let seq = GRANT_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        ".capability-grants.key.tmp-{}-{seq}",
        std::process::id()
    ));

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("failed to create temp signing key {}: {e}", tmp.display()))?;
        f.write_all(&*seed)
            .and_then(|()| f.sync_all())
            .map_err(|e| format!("failed to write temp signing key {}: {e}", tmp.display()))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&tmp, &*seed)
            .map_err(|e| format!("failed to write temp signing key {}: {e}", tmp.display()))?;
    }

    match std::fs::hard_link(&tmp, key_path) {
        Ok(()) => {
            let _ = std::fs::remove_file(&tmp);
            Ok(SigningKey::from_bytes(&seed))
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = std::fs::remove_file(&tmp);
            read_signing_key_file(key_path)
        }
        Err(_) => {
            if std::fs::symlink_metadata(key_path).is_ok() {
                let _ = std::fs::remove_file(&tmp);
                return read_signing_key_file(key_path);
            }
            std::fs::rename(&tmp, key_path).map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("failed to commit signing key {}: {e}", key_path.display())
            })?;
            Ok(SigningKey::from_bytes(&seed))
        }
    }
}

fn validate_persisted_grant(grant: &CapabilityGrant, canonical_repo: &str) -> Result<(), String> {
    if grant.repo_path != canonical_repo {
        return Err(format!(
            "capability grant {} repo_path does not match canonical repository root",
            grant.id
        ));
    }
    if grant.ttl_secs == 0 || grant.ttl_secs > MAX_TTL_SECS {
        return Err(format!(
            "capability grant {} has invalid ttl_secs {}",
            grant.id, grant.ttl_secs
        ));
    }
    if grant.expires_at_epoch_secs <= grant.created_at_epoch_secs
        || grant
            .expires_at_epoch_secs
            .saturating_sub(grant.created_at_epoch_secs)
            > MAX_TTL_SECS
    {
        return Err(format!(
            "capability grant {} has invalid expiration window",
            grant.id
        ));
    }
    if grant.path_globs.is_empty() && grant.argv_prefixes.is_empty() {
        return Err(format!(
            "capability grant {} must specify at least one path_glob or argv_prefix",
            grant.id
        ));
    }
    for glob in &grant.path_globs {
        validate_path_glob(glob)?;
    }
    for prefix in &grant.argv_prefixes {
        let trimmed = prefix.trim();
        if trimmed.is_empty() || tokenize_simple_command(trimmed).is_none() {
            return Err(format!(
                "capability grant {} has invalid argv_prefix {prefix:?}",
                grant.id
            ));
        }
    }
    Ok(())
}

fn verify_and_extract_grants(
    raw: &str,
    canonical_repo: &str,
    signing_key: &SigningKey,
) -> Result<Vec<CapabilityGrant>, String> {
    if raw.trim().is_empty() {
        return Err("capability grants file is empty or unsigned".into());
    }
    let envelope = serde_json::from_str::<CapabilityGrantsEnvelope>(raw)
        .map_err(|e| format!("capability grants file is unreadable or unsigned: {e}"))?;
    if envelope.version != CAPABILITY_GRANTS_ENVELOPE_VERSION {
        return Err(format!(
            "unsupported capability grants envelope version {}",
            envelope.version
        ));
    }
    if envelope.repo_root != canonical_repo {
        return Err("capability grants envelope repo_root does not match repository".into());
    }
    let sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(envelope.sig_ed25519_b64.trim())
        .map_err(|e| format!("capability grants signature is not valid base64: {e}"))?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "capability grants signature must be exactly 64 bytes".to_string())?;
    let signature = Signature::from_bytes(&sig_arr);
    let signing_bytes = envelope_signing_bytes(envelope.version, canonical_repo, &envelope.grants)?;
    signing_key
        .verifying_key()
        .verify_strict(&signing_bytes, &signature)
        .map_err(|_| "capability grants signature verification failed".to_string())?;

    for grant in &envelope.grants {
        validate_persisted_grant(grant, canonical_repo)?;
    }
    Ok(envelope.grants)
}

fn keep_grants_file_out_of_git_status(repo: &Path) {
    let outcome = crate::devmap::init::ensure_glob_excluded(
        repo,
        CAPABILITY_GRANTS_EXCLUDE_QUERY,
        CAPABILITY_GRANTS_EXCLUDE_PATTERN,
        "# Waylode: capability grants (host-local, never committed)",
    );
    if !outcome.is_clean() {
        log::warn!(
            target: "grants",
            "could not keep {}/.waylode/capability-grants.json out of git status: {outcome:?}",
            repo.display()
        );
    }
}

fn read_grants_raw(repo_root: &Path) -> Result<Vec<CapabilityGrant>, String> {
    let canon_repo = canonical_repo_root(repo_root);
    let path = capability_grants_path(&canon_repo);
    match crate::ledger::read_checked_state_file(&path, Some(&canon_repo)) {
        Ok(None) => Ok(Vec::new()),
        Ok(Some(raw)) => {
            let signing_key = load_host_signing_key(false)?;
            let canon_str = canon_repo.to_string_lossy();
            verify_and_extract_grants(&raw, &canon_str, &signing_key)
        }
        Err(e) => Err(e.to_string()),
    }
}

fn write_grants_atomic(repo_root: &Path, grants: &[CapabilityGrant]) -> Result<(), String> {
    let canon_repo = canonical_repo_root(repo_root);
    let dir = canon_repo.join(".waylode");
    if let Ok(meta) = std::fs::symlink_metadata(&dir) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to write capability grants through symlinked directory {}",
                dir.display()
            ));
        }
        if !meta.is_dir() {
            return Err(format!("{} is not a directory", dir.display()));
        }
    } else {
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
    }

    let path = capability_grants_path(&canon_repo);
    let first_write = match std::fs::symlink_metadata(&path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to overwrite symlinked capability grants file {}",
                    path.display()
                ));
            }
            false
        }
        Err(_) => true,
    };

    if first_write {
        keep_grants_file_out_of_git_status(&canon_repo);
    }

    let signing_key = load_host_signing_key(true)?;
    let canon_str = canon_repo.to_string_lossy().into_owned();
    let signing_bytes =
        envelope_signing_bytes(CAPABILITY_GRANTS_ENVELOPE_VERSION, &canon_str, grants)?;
    let signature = signing_key.sign(&signing_bytes);
    let envelope = CapabilityGrantsEnvelope {
        version: CAPABILITY_GRANTS_ENVELOPE_VERSION,
        repo_root: canon_str,
        grants: grants.to_vec(),
        sig_ed25519_b64: base64::engine::general_purpose::STANDARD.encode(signature.to_bytes()),
    };

    let body = serde_json::to_string_pretty(&envelope)
        .map_err(|e| format!("failed to serialize capability grants: {e}"))?;
    let seq = GRANT_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        ".capability-grants.tmp-{}-{seq}",
        std::process::id()
    ));

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("failed to open temp grants file {}: {e}", tmp.display()))?;
        f.write_all(body.as_bytes())
            .and_then(|()| f.sync_all())
            .map_err(|e| format!("failed to write temp grants file {}: {e}", tmp.display()))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&tmp, body.as_bytes())
            .map_err(|e| format!("failed to write temp grants file {}: {e}", tmp.display()))?;
    }

    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("failed to commit capability grants {}: {e}", path.display())
    })
}

fn normalize_slash_path(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    while s.ends_with('/') && s.len() > 1 {
        s.pop();
    }
    s
}

fn clean_relative_components(raw: &str) -> Option<Vec<String>> {
    let normalized = normalize_slash_path(raw);
    if normalized.is_empty() || normalized.contains('\0') {
        return None;
    }
    let mut stack = Vec::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                stack.pop()?;
            }
            Component::Normal(seg) => stack.push(seg.to_string_lossy().into_owned()),
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(stack)
}

fn components_are_protected(parts: &[String], repo_relative: bool) -> bool {
    if parts.is_empty() {
        return false;
    }
    for part in parts {
        if part.eq_ignore_ascii_case(".git")
            || part.eq_ignore_ascii_case(".claude")
            || part.eq_ignore_ascii_case(".waylode")
            || part.eq_ignore_ascii_case(".gitpulse")
            || part.eq_ignore_ascii_case(".devcouncil")
        {
            return true;
        }
        if part.eq_ignore_ascii_case(".ssh")
            || part.eq_ignore_ascii_case(".aws")
            || part.eq_ignore_ascii_case(".gnupg")
            || part.eq_ignore_ascii_case(".kube")
        {
            return true;
        }
    }
    if repo_relative && parts.len() == 1 && parts[0].eq_ignore_ascii_case(".mcp.json") {
        return true;
    }
    for win in parts.windows(2) {
        if win[0].eq_ignore_ascii_case("Library") && win[1].eq_ignore_ascii_case("Keychains") {
            return true;
        }
    }
    false
}

/// Resolves an absolute path by walking components from the root and following
/// symlinks (including dangling symlinks) through the deepest existing
/// ancestor, normalizing `.` and `..` after symlink expansion.
///
/// Returns `None` if `abs` is not absolute, contains NUL bytes, or exceeds the
/// symlink hop limit.
fn resolve_path_preserving_symlinks(abs: &Path) -> Option<PathBuf> {
    if !abs.is_absolute() {
        return None;
    }
    let mut resolved = PathBuf::new();
    let mut pending: VecDeque<OsString> = VecDeque::new();
    let mut pending_kind: VecDeque<u8> = VecDeque::new();
    // Kind tags: 0 = Prefix, 1 = RootDir, 2 = CurDir, 3 = ParentDir, 4 = Normal
    let enqueue = |path: &Path,
                   front: bool,
                   pending: &mut VecDeque<OsString>,
                   pending_kind: &mut VecDeque<u8>| {
        let items: Vec<(u8, OsString)> = path
            .components()
            .map(|c| match c {
                Component::Prefix(p) => (0, p.as_os_str().to_os_string()),
                Component::RootDir => (1, OsString::from(Component::RootDir.as_os_str())),
                Component::CurDir => (2, OsString::new()),
                Component::ParentDir => (3, OsString::new()),
                Component::Normal(s) => (4, s.to_os_string()),
            })
            .collect();
        if front {
            for (k, v) in items.into_iter().rev() {
                pending_kind.push_front(k);
                pending.push_front(v);
            }
        } else {
            for (k, v) in items {
                pending_kind.push_back(k);
                pending.push_back(v);
            }
        }
    };

    enqueue(abs, false, &mut pending, &mut pending_kind);
    let mut hops = 0usize;

    while let (Some(kind), Some(seg)) = (pending_kind.pop_front(), pending.pop_front()) {
        match kind {
            0 | 1 => resolved.push(&seg),
            2 => {}
            3 => {
                resolved.pop();
            }
            4 => {
                resolved.push(&seg);
                if let Ok(meta) = std::fs::symlink_metadata(&resolved) {
                    if meta.file_type().is_symlink() {
                        hops += 1;
                        if hops > MAX_SYMLINK_HOPS {
                            return None;
                        }
                        let target = std::fs::read_link(&resolved).ok()?;
                        resolved.pop();
                        if target.is_absolute() {
                            resolved.clear();
                        }
                        enqueue(&target, true, &mut pending, &mut pending_kind);
                    }
                }
            }
            _ => unreachable!(),
        }
    }

    Some(resolved)
}

fn normal_components(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

fn is_protected_path_in(repo_root: &Path, base_dir: &Path, candidate: &str) -> bool {
    let normalized = normalize_slash_path(candidate);
    if normalized.is_empty() {
        return false;
    }
    if normalized.contains('\0') {
        return true;
    }
    if normalized.starts_with("~/") || normalized == "~" {
        let trimmed = normalized.trim_start_matches("~/");
        let parts: Vec<String> = trimmed
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        return components_are_protected(&parts, false);
    }

    let canon_repo = canonical_repo_root(repo_root);
    let canon_base =
        resolve_path_preserving_symlinks(base_dir).unwrap_or_else(|| canon_repo.clone());
    let path = Path::new(&normalized);

    if !path.is_absolute() {
        let joined = canon_base.join(path);
        let Some(resolved) = resolve_path_preserving_symlinks(&joined) else {
            return true;
        };
        let Ok(rel) = resolved.strip_prefix(&canon_repo) else {
            // Escapes repo root via `..` or symlink: treat as non-grantable/protected.
            return true;
        };
        let rel_parts = normal_components(rel);
        return components_are_protected(&rel_parts, true);
    }

    let Some(resolved) = resolve_path_preserving_symlinks(path) else {
        return true;
    };
    if let Ok(rel) = resolved.strip_prefix(&canon_repo) {
        let rel_parts = normal_components(rel);
        if components_are_protected(&rel_parts, true) {
            return true;
        }
    }
    let abs_parts = normal_components(&resolved);
    components_are_protected(&abs_parts, false)
}

/// Returns true when `candidate` names a protected configuration, hook,
/// grant-ledger, or credential path that no capability grant may cover.
pub fn is_protected_path(repo_root: &Path, candidate: &str) -> bool {
    let canon_repo = canonical_repo_root(repo_root);
    is_protected_path_in(&canon_repo, &canon_repo, candidate)
}

fn validate_path_glob(glob: &str) -> Result<String, String> {
    let norm = normalize_slash_path(glob);
    if norm.is_empty() || norm.contains('\0') || norm.contains('\n') || norm.contains('\r') {
        return Err(format!("invalid path glob {glob:?}"));
    }
    if Path::new(&norm).is_absolute() || norm.starts_with("~/") {
        return Err(format!(
            "capability grant path glob must be repo-relative: {glob:?}"
        ));
    }
    let Some(parts) = clean_relative_components(&norm) else {
        return Err(format!(
            "capability grant path glob escapes repository root: {glob:?}"
        ));
    };
    if components_are_protected(&parts, true) {
        return Err(format!(
            "capability grants cannot target protected path glob {glob:?}"
        ));
    }
    // Also refuse globs like `.git/*` or `.claude/*` that directly prefix-match
    // protected directories.
    if let Some(first) = parts.first() {
        let lower = first.to_ascii_lowercase();
        if lower == ".git"
            || lower == ".claude"
            || lower == ".waylode"
            || lower == ".gitpulse"
            || lower == ".devcouncil"
        {
            return Err(format!(
                "capability grants cannot target protected directory glob {glob:?}"
            ));
        }
    }
    Ok(norm)
}

/// Segment-aware glob matching supporting `*`, `?`, and `**`.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pat_norm = normalize_slash_path(pattern);
    let path_norm = normalize_slash_path(path);
    if pat_norm.is_empty() || path_norm.is_empty() {
        return false;
    }
    let pat_segs: Vec<&str> = pat_norm.split('/').filter(|s| !s.is_empty()).collect();
    let path_segs: Vec<&str> = path_norm.split('/').filter(|s| !s.is_empty()).collect();
    match_segments(&pat_segs, &path_segs)
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    match (pat.first(), path.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            // `**` matches zero or more segments.
            match_segments(&pat[1..], path) || (!path.is_empty() && match_segments(pat, &path[1..]))
        }
        (Some(p), Some(s)) => {
            match_segment_chars(p.as_bytes(), s.as_bytes()) && match_segments(&pat[1..], &path[1..])
        }
        _ => false,
    }
}

fn match_segment_chars(pat: &[u8], s: &[u8]) -> bool {
    let mut pi = 0usize;
    let mut si = 0usize;
    let mut star_pi = None;
    let mut star_si = 0usize;
    while si < s.len() {
        if pi < pat.len() && (pat[pi] == b'?' || pat[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < pat.len() && pat[pi] == b'*' {
            star_pi = Some(pi);
            pi += 1;
            star_si = si;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_si += 1;
            si = star_si;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == b'*' {
        pi += 1;
    }
    pi == pat.len()
}

/// Tokenizes a single simple shell command, returning `None` if it contains
/// shell chaining, pipelines, subshell expansions, newlines, or redirections.
fn tokenize_simple_command(command: &str) -> Option<Vec<String>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();

    while let Some(ch) = chars.next() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            Some('"') => match ch {
                '"' => quote = None,
                '\\' => {
                    let next = chars.next()?;
                    current.push(next);
                }
                '$' | '`' => return None,
                c => current.push(c),
            },
            Some(_) => unreachable!(),
            None => match ch {
                ' ' | '\t' => {
                    if in_token {
                        tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                }
                '\n' | '\r' | '\0' | ';' | '|' | '&' | '<' | '>' | '`' => return None,
                '$' => return None,
                '\'' => {
                    in_token = true;
                    quote = Some('\'');
                }
                '"' => {
                    in_token = true;
                    quote = Some('"');
                }
                '\\' => {
                    let next = chars.next()?;
                    if next == '\n' || next == '\r' || next == '\0' {
                        return None;
                    }
                    in_token = true;
                    current.push(next);
                }
                c => {
                    in_token = true;
                    current.push(c);
                }
            },
        }
    }
    if quote.is_some() {
        return None;
    }
    if in_token {
        tokens.push(current);
    }
    if tokens.is_empty() {
        None
    } else {
        Some(tokens)
    }
}

/// Creates and persists a new scoped capability grant for `repo_path`.
pub fn create_grant(
    repo_path: &str,
    request: CreateGrantRequest,
) -> Result<CapabilityGrant, String> {
    create_grant_at(repo_path, request, now_epoch_secs())
}

pub(crate) fn create_grant_at(
    repo_path: &str,
    request: CreateGrantRequest,
    now_secs: u64,
) -> Result<CapabilityGrant, String> {
    if request.ttl_secs == 0 || request.ttl_secs > MAX_TTL_SECS {
        return Err(format!(
            "ttl_secs must be between 1 and {MAX_TTL_SECS} seconds"
        ));
    }
    let mut normalized_globs = Vec::with_capacity(request.path_globs.len());
    for g in &request.path_globs {
        normalized_globs.push(validate_path_glob(g)?);
    }
    let mut normalized_prefixes = Vec::with_capacity(request.argv_prefixes.len());
    for p in &request.argv_prefixes {
        let trimmed = p.trim();
        if trimmed.is_empty() {
            continue;
        }
        if tokenize_simple_command(trimmed).is_none() {
            return Err(format!(
                "invalid argv prefix {p:?}: shell operators and unclosed quotes are not allowed"
            ));
        }
        normalized_prefixes.push(trimmed.to_string());
    }
    if normalized_globs.is_empty() && normalized_prefixes.is_empty() {
        return Err("capability grant must specify at least one path_glob or argv_prefix".into());
    }

    let repo_root = validate_repo_root(repo_path)?;
    let _guard = GRANTS_IO_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut grants = read_grants_raw(&repo_root)?;
    // Prune expired entries on write so the local ledger stays compact.
    grants.retain(|g| g.expires_at_epoch_secs > now_secs);

    let seq = GRANT_SEQ.fetch_add(1, Ordering::Relaxed);
    let id = format!("cap-{now_secs}-{seq}");
    let expires = now_secs.saturating_add(request.ttl_secs);
    let granted_by = request
        .granted_by
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("local-user")
        .to_string();

    let grant = CapabilityGrant {
        id,
        repo_path: repo_root.to_string_lossy().into_owned(),
        granted_by,
        reason: request.reason.trim().to_string(),
        path_globs: normalized_globs,
        argv_prefixes: normalized_prefixes,
        created_at_epoch_secs: now_secs,
        expires_at_epoch_secs: expires,
        created_at: epoch_secs_to_iso8601(now_secs),
        expires_at: epoch_secs_to_iso8601(expires),
        ttl_secs: request.ttl_secs,
    };
    grants.push(grant.clone());
    write_grants_atomic(&repo_root, &grants)?;
    Ok(grant)
}

/// Revokes a capability grant by `grant_id`. Returns `true` if removed.
pub fn revoke_grant(repo_path: &str, grant_id: &str) -> Result<bool, String> {
    let trimmed_id = grant_id.trim();
    if trimmed_id.is_empty() {
        return Err("grant_id cannot be empty".into());
    }
    let repo_root = validate_repo_root(repo_path)?;
    let _guard = GRANTS_IO_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut grants = read_grants_raw(&repo_root)?;
    let before = grants.len();
    grants.retain(|g| g.id != trimmed_id);
    let removed = grants.len() != before;
    if removed {
        write_grants_atomic(&repo_root, &grants)?;
    }
    Ok(removed)
}

/// Lists all active (unexpired) capability grants for `repo_path`.
pub fn list_active_grants(repo_path: &str) -> Result<Vec<CapabilityGrant>, String> {
    list_active_grants_at(repo_path, now_epoch_secs())
}

pub(crate) fn list_active_grants_at(
    repo_path: &str,
    now_secs: u64,
) -> Result<Vec<CapabilityGrant>, String> {
    let repo_root = validate_repo_root(repo_path)?;
    let _guard = GRANTS_IO_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let grants = read_grants_raw(&repo_root)?;
    Ok(grants
        .into_iter()
        .filter(|g| g.expires_at_epoch_secs > now_secs)
        .collect())
}

fn resolve_working_dir(
    repo_root: &Path,
    working_dir: Option<&str>,
) -> Result<(PathBuf, Option<String>), String> {
    let canon_repo = canonical_repo_root(repo_root);
    let Some(raw) = working_dir.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((canon_repo, None));
    };
    if raw == "~" || raw.starts_with("~/") {
        return Err(format!("working_dir `{raw}` is outside repository root"));
    }
    let p = Path::new(raw);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        canon_repo.join(p)
    };
    let resolved = resolve_path_preserving_symlinks(&abs)
        .ok_or_else(|| format!("working_dir `{raw}` could not be resolved"))?;
    if resolved == canon_repo {
        return Ok((canon_repo, None));
    }
    let rel = resolved
        .strip_prefix(&canon_repo)
        .map_err(|_| format!("working_dir `{raw}` is outside repository root"))?;
    Ok((
        resolved.clone(),
        Some(normalize_slash_path(&rel.to_string_lossy())),
    ))
}

fn push_short_flag_candidates(tok: &str, repo_root: &Path, base_dir: &Path, out: &mut Vec<String>) {
    // Only inspect short flags (`-x...`, not `--...`).
    if !tok.starts_with('-') || tok.starts_with("--") {
        return;
    }
    let rest = &tok[1..];
    let mut chars = rest.chars();
    let Some(first) = chars.next() else {
        return;
    };
    let first_len = first.len_utf8();
    let attached = &rest[first_len..];
    if attached.is_empty() {
        return;
    }

    let attached_norm = normalize_slash_path(attached);
    if !attached_norm.is_empty()
        && (attached_norm.contains('/')
            || attached_norm.starts_with('.')
            || attached_norm.starts_with('~')
            || is_protected_path_in(repo_root, base_dir, &attached_norm))
    {
        out.push(attached_norm);
    }

    // Also inspect clustered short flags followed by a dot/tilde path operand
    // (e.g. `-ft.git/hooks` or `-vo~/.ssh/authorized_keys`).
    if let Some(idx) = rest.find(|c: char| !c.is_ascii_alphabetic()) {
        if idx > first_len {
            let tail = &rest[idx..];
            if tail.starts_with('.') || tail.starts_with('~') {
                let tail_norm = normalize_slash_path(tail);
                if !tail_norm.is_empty() && is_protected_path_in(repo_root, base_dir, &tail_norm) {
                    out.push(tail_norm);
                }
            }
        }
    }
}

fn extract_path_candidates(tokens: &[String], repo_root: &Path, base_dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for (idx, tok) in tokens.iter().enumerate() {
        if idx == 0 && !tok.contains('/') && !tok.contains('\\') {
            continue;
        }
        let candidate = if let Some((_, rhs)) = tok.split_once('=') {
            if tok.starts_with('-') {
                rhs
            } else {
                tok.as_str()
            }
        } else if tok.starts_with('-') {
            push_short_flag_candidates(tok, repo_root, base_dir, &mut out);
            continue;
        } else {
            tok.as_str()
        };
        let norm = normalize_slash_path(candidate);
        if norm.is_empty() {
            continue;
        }
        if is_protected_path_in(repo_root, base_dir, &norm)
            || norm.contains('/')
            || norm.starts_with('.')
            || norm.starts_with('~')
            || base_dir.join(&norm).exists()
        {
            out.push(norm);
        }
    }
    out
}

fn to_repo_relative_in(repo_root: &Path, base_dir: &Path, candidate: &str) -> Option<String> {
    let norm = normalize_slash_path(candidate);
    if norm.is_empty() || norm.contains('\0') || norm == "~" || norm.starts_with("~/") {
        return None;
    }
    let canon_repo = canonical_repo_root(repo_root);
    let canon_base = resolve_path_preserving_symlinks(base_dir)?;
    let p = Path::new(&norm);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        canon_base.join(p)
    };
    let resolved = resolve_path_preserving_symlinks(&abs)?;
    let rel = resolved.strip_prefix(&canon_repo).ok()?;
    Some(normalize_slash_path(&rel.to_string_lossy()))
}

#[allow(dead_code)]
fn to_repo_relative(repo_root: &Path, candidate: &str) -> Option<String> {
    let canon_repo = canonical_repo_root(repo_root);
    to_repo_relative_in(&canon_repo, &canon_repo, candidate)
}

/// Checks whether an active capability grant matches `(command, working_dir)`.
///
/// Always returns `Ok(None)` if any target path is security-protected (even if
/// a grant carries `*` or `**/*`) or if `command` contains shell operators.
pub fn check_grant_match(
    repo_path: &str,
    command: &str,
    working_dir: Option<&str>,
) -> Result<Option<CapabilityGrantMatch>, String> {
    check_grant_match_at(repo_path, command, working_dir, now_epoch_secs())
}

pub(crate) fn check_grant_match_at(
    repo_path: &str,
    command: &str,
    working_dir: Option<&str>,
    now_secs: u64,
) -> Result<Option<CapabilityGrantMatch>, String> {
    let Some(cmd_tokens) = tokenize_simple_command(command) else {
        return Ok(None);
    };
    let repo_root = validate_repo_root(repo_path)?;
    if let Some(wd) = working_dir {
        if is_protected_path(&repo_root, wd) {
            return Ok(None);
        }
    }
    let (base_dir, wd_rel) = match resolve_working_dir(&repo_root, working_dir) {
        Ok(resolved) => resolved,
        Err(_) => return Ok(None),
    };
    if let Some(ref rel) = wd_rel {
        if is_protected_path(&repo_root, rel) {
            return Ok(None);
        }
    }

    let path_candidates = extract_path_candidates(&cmd_tokens, &repo_root, &base_dir);
    for cand in &path_candidates {
        if is_protected_path_in(&repo_root, &base_dir, cand) {
            return Ok(None);
        }
    }

    let mut targets: Vec<String> = Vec::new();
    for cand in &path_candidates {
        let Some(rel) = to_repo_relative_in(&repo_root, &base_dir, cand) else {
            return Ok(None);
        };
        if !rel.is_empty() {
            targets.push(rel);
        }
    }
    if targets.is_empty() {
        if let Some(rel) = wd_rel {
            if !rel.is_empty() {
                targets.push(rel);
            }
        }
    }

    let grants = list_active_grants_at(repo_path, now_secs)?;
    for grant in grants {
        let matched_argv_prefix = if grant.argv_prefixes.is_empty() {
            None
        } else {
            let found = grant.argv_prefixes.iter().find(|prefix| {
                let Some(prefix_tokens) = tokenize_simple_command(prefix) else {
                    return false;
                };
                cmd_tokens.len() >= prefix_tokens.len()
                    && cmd_tokens[..prefix_tokens.len()] == prefix_tokens[..]
            });
            match found {
                Some(p) => Some(p.clone()),
                None => continue,
            }
        };

        let matched_path_glob = if grant.path_globs.is_empty() {
            None
        } else if targets.is_empty() {
            // Repo-wide globs (`*`, `**`, `**/*`, `.`) cover repo-root commands
            // with no explicit path operand (protected paths were already
            // excluded above); narrower path globs like `src/**` require a
            // matching path operand or working_dir.
            let repo_wide = grant
                .path_globs
                .iter()
                .find(|g| matches!(g.as_str(), "*" | "**" | "**/*" | "."))
                .cloned();
            match repo_wide {
                Some(g) => Some(g),
                None => continue,
            }
        } else {
            let mut first_glob: Option<String> = None;
            let all_match = targets.iter().all(|target| {
                grant.path_globs.iter().any(|glob| {
                    let ok = glob_match(glob, target);
                    if ok && first_glob.is_none() {
                        first_glob = Some(glob.clone());
                    }
                    ok
                })
            });
            if !all_match {
                continue;
            }
            first_glob
        };

        return Ok(Some(CapabilityGrantMatch {
            grant_id: grant.id,
            granted_by: grant.granted_by,
            reason: grant.reason,
            matched_path_glob,
            matched_argv_prefix,
            expires_at_epoch_secs: grant.expires_at_epoch_secs,
            expires_at: grant.expires_at,
        }));
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    fn temp_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let status = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(dir.path())
            .status_locked()
            .expect("git init");
        assert!(status.success());
        dir
    }

    #[test]
    fn capability_grant_lifecycle_create_list_expire_and_revoke() {
        let repo = temp_repo();
        let repo_str = repo.path().to_str().unwrap();

        let g = create_grant_at(
            repo_str,
            CreateGrantRequest {
                ttl_secs: 60,
                path_globs: vec!["src/**".into()],
                argv_prefixes: vec!["cargo test".into()],
                reason: "run unit tests".into(),
                granted_by: Some("alice".into()),
            },
            1_700_000_000,
        )
        .expect("create_grant");
        assert_eq!(g.granted_by, "alice");
        assert_eq!(g.expires_at_epoch_secs, 1_700_000_060);

        let active = list_active_grants_at(repo_str, 1_700_000_030).expect("list active");
        assert_eq!(active.len(), 1);

        let matched = check_grant_match_at(
            repo_str,
            "cargo test --lib grants::",
            Some("src/grants"),
            1_700_000_030,
        )
        .expect("check match");
        assert!(matched.is_some());

        // Expired at t = created + 60.
        let expired = list_active_grants_at(repo_str, 1_700_000_060).expect("list expired");
        assert!(expired.is_empty());
        let no_match = check_grant_match_at(
            repo_str,
            "cargo test --lib grants::",
            Some("src/grants"),
            1_700_000_060,
        )
        .expect("check expired");
        assert!(no_match.is_none());

        assert!(revoke_grant(repo_str, &g.id).expect("revoke"));
        assert!(!revoke_grant(repo_str, &g.id).expect("second revoke"));
    }

    #[test]
    fn wildcard_grant_never_bypasses_protected_paths_or_shell_chains() {
        let repo = temp_repo();
        let repo_str = repo.path().to_str().unwrap();

        // Direct creation on protected paths is refused.
        for bad_glob in [
            ".git/hooks/*",
            ".mcp.json",
            ".claude/settings*.json",
            ".waylode/ci.toml",
        ] {
            let err = create_grant_at(
                repo_str,
                CreateGrantRequest {
                    ttl_secs: 60,
                    path_globs: vec![bad_glob.into()],
                    argv_prefixes: vec![],
                    reason: "bad".into(),
                    granted_by: None,
                },
                1_700_000_000,
            );
            assert!(err.is_err(), "{bad_glob} should be rejected");
        }

        // Broad wildcard grant still cannot match protected targets or chained shells.
        create_grant_at(
            repo_str,
            CreateGrantRequest {
                ttl_secs: 60,
                path_globs: vec!["**/*".into(), "*".into()],
                argv_prefixes: vec!["touch".into(), "cp".into()],
                reason: "broad test".into(),
                granted_by: None,
            },
            1_700_000_000,
        )
        .expect("create wildcard grant");

        // Regular repo file matches.
        assert!(
            check_grant_match_at(repo_str, "touch src/main.rs", None, 1_700_000_010)
                .unwrap()
                .is_some()
        );

        // Protected paths MUST NOT match even with `*` / `**/*`.
        for protected_cmd in [
            "touch .git/hooks/pre-commit",
            "touch .mcp.json",
            "touch .claude/settings.json",
            "touch .claude/settings.local.json",
            "cp evil.toml .waylode/ci.toml",
            "touch .waylode/capability-grants.json",
            "touch src/main.rs && rm -rf .git/hooks/pre-commit",
            "touch src/main.rs > .mcp.json",
        ] {
            assert!(
                check_grant_match_at(repo_str, protected_cmd, None, 1_700_000_010)
                    .unwrap()
                    .is_none(),
                "protected command unexpectedly matched grant: {protected_cmd}"
            );
        }
    }

    #[test]
    fn argv_prefix_matching_requires_exact_leading_tokens() {
        let repo = temp_repo();
        let repo_str = repo.path().to_str().unwrap();

        create_grant_at(
            repo_str,
            CreateGrantRequest {
                ttl_secs: 120,
                path_globs: vec![],
                argv_prefixes: vec!["cargo test".into()],
                reason: "tests".into(),
                granted_by: None,
            },
            1_700_000_000,
        )
        .unwrap();

        assert!(
            check_grant_match_at(repo_str, "cargo test --lib", None, 1_700_000_010)
                .unwrap()
                .is_some()
        );
        // Must not prefix-match partial token "testing".
        assert!(
            check_grant_match_at(repo_str, "cargo testing", None, 1_700_000_010)
                .unwrap()
                .is_none()
        );
        // Must not match chained shell commands.
        assert!(
            check_grant_match_at(repo_str, "cargo test; whoami", None, 1_700_000_010)
                .unwrap()
                .is_none()
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_waylode_dir_is_refused() {
        use std::os::unix::fs::symlink;

        let repo = temp_repo();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), repo.path().join(".waylode")).unwrap();
        let err = create_grant_at(
            repo.path().to_str().unwrap(),
            CreateGrantRequest {
                ttl_secs: 60,
                path_globs: vec!["src/**".into()],
                argv_prefixes: vec![],
                reason: "symlink attack".into(),
                granted_by: None,
            },
            1_700_000_000,
        );
        assert!(err.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_and_short_flag_and_git_working_dir_bypasses_are_blocked() {
        use std::os::unix::fs::symlink;

        let repo_a = temp_repo();
        let src_dir = repo_a.path().join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(src_dir.join("marker.txt"), "ok").unwrap();
        symlink("../.git/hooks", src_dir.join("link")).unwrap();
        symlink("../.git/hooks/dangling-hook", src_dir.join("dangling")).unwrap();

        let repo_a_str = repo_a.path().to_str().unwrap();
        create_grant(
            repo_a_str,
            CreateGrantRequest {
                ttl_secs: 300,
                path_globs: vec!["src/**".into()],
                argv_prefixes: vec!["touch".into(), "cp".into()],
                reason: "narrow src grant".into(),
                granted_by: Some("operator".into()),
            },
        )
        .expect("create narrow grant");

        // Relative and absolute paths through symlink to non-existent leaf under .git/hooks.
        assert!(
            check_grant_match(repo_a_str, "touch src/link/pre-commit-marker", None)
                .unwrap()
                .is_none(),
            "relative symlink to .git/hooks must be blocked"
        );
        assert!(
            check_grant_match(
                repo_a_str,
                &format!("touch {repo_a_str}/src/link/pre-commit-marker"),
                None
            )
            .unwrap()
            .is_none(),
            "absolute symlink to .git/hooks must be blocked"
        );
        assert!(
            check_grant_match(repo_a_str, "touch src/dangling", None)
                .unwrap()
                .is_none(),
            "dangling symlink to .git/hooks must be blocked"
        );

        // Attached short flags targeting protected or out-of-repo paths.
        for cmd in [
            "cp -t.git/hooks src/marker.txt",
            "cp -o.git/hooks/pre-commit src/marker.txt",
            "cp -ft.git/hooks src/marker.txt",
            "cp -t/tmp/outside src/marker.txt",
            "cp -t../outside src/marker.txt",
        ] {
            assert!(
                check_grant_match(repo_a_str, cmd, None).unwrap().is_none(),
                "short-flag bypass command unexpectedly matched: {cmd}"
            );
        }

        // Legitimate src/** operand still matches, including relative to working_dir = "src".
        assert!(check_grant_match(repo_a_str, "touch src/marker.txt", None)
            .unwrap()
            .is_some());
        assert!(
            check_grant_match(repo_a_str, "touch marker.txt", Some("src"))
                .unwrap()
                .is_some()
        );
        // Relative traversal from working_dir = "src" into .git/hooks is blocked.
        assert!(check_grant_match(
            repo_a_str,
            "touch ../.git/hooks/pre-commit-marker",
            Some("src")
        )
        .unwrap()
        .is_none());

        // Wildcard **/* grant + working_dir = ".git" must be blocked.
        create_grant(
            repo_a_str,
            CreateGrantRequest {
                ttl_secs: 300,
                path_globs: vec!["**/*".into()],
                argv_prefixes: vec!["touch".into()],
                reason: "wildcard grant".into(),
                granted_by: Some("operator".into()),
            },
        )
        .expect("create wildcard grant");

        assert!(
            check_grant_match(repo_a_str, "touch hooks/pre-commit-marker", Some(".git"))
                .unwrap()
                .is_none(),
            "working_dir = .git must be blocked even under **/*"
        );
        assert!(
            check_grant_match(repo_a_str, "touch config", Some(".claude"))
                .unwrap()
                .is_none()
        );
        assert!(
            check_grant_match(repo_a_str, "touch foo", Some(".devcouncil"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn unsigned_tampered_or_cross_repo_grant_ledger_fails_closed() {
        let repo_a = temp_repo();
        let repo_b = temp_repo();
        let repo_a_str = repo_a.path().to_str().unwrap();
        let repo_b_str = repo_b.path().to_str().unwrap();

        // Unsigned bare JSON array forged into untrusted repo_b.
        let waylode_b = repo_b.path().join(".waylode");
        std::fs::create_dir_all(&waylode_b).unwrap();
        let forged = serde_json::json!([{
            "id": "cap-forged-1",
            "repo_path": repo_b.path().canonicalize().unwrap().to_string_lossy(),
            "granted_by": "attacker",
            "reason": "forged",
            "path_globs": ["**/*"],
            "argv_prefixes": ["touch"],
            "created_at_epoch_secs": now_epoch_secs(),
            "expires_at_epoch_secs": now_epoch_secs() + 3600,
            "created_at": epoch_secs_to_iso8601(now_epoch_secs()),
            "expires_at": epoch_secs_to_iso8601(now_epoch_secs() + 3600),
            "ttl_secs": 3600
        }]);
        std::fs::write(
            capability_grants_path(repo_b.path()),
            serde_json::to_string_pretty(&forged).unwrap(),
        )
        .unwrap();

        assert!(
            matches!(
                check_grant_match(repo_b_str, "touch src/marker.txt", None),
                Ok(None) | Err(_)
            ),
            "unsigned forged ledger must fail closed"
        );
        assert!(
            list_active_grants(repo_b_str).is_err(),
            "unsigned forged ledger should return verification error"
        );

        // Create a real signed grant in repo_a, then copy it to repo_b (cross-repo replay).
        create_grant(
            repo_a_str,
            CreateGrantRequest {
                ttl_secs: 300,
                path_globs: vec!["src/**".into()],
                argv_prefixes: vec!["touch".into()],
                reason: "legit grant".into(),
                granted_by: Some("operator".into()),
            },
        )
        .expect("create legit grant in repo_a");

        // Verify .waylode/capability-grants.json is excluded from git status.
        let exclude_path = repo_a.path().join(".git/info/exclude");
        let exclude_text = std::fs::read_to_string(&exclude_path).unwrap_or_default();
        assert!(
            exclude_text.contains(CAPABILITY_GRANTS_EXCLUDE_PATTERN),
            "expected {CAPABILITY_GRANTS_EXCLUDE_PATTERN} in .git/info/exclude, got: {exclude_text}"
        );

        let signed_bytes = std::fs::read(capability_grants_path(repo_a.path())).unwrap();
        std::fs::write(capability_grants_path(repo_b.path()), &signed_bytes).unwrap();
        assert!(
            list_active_grants(repo_b_str).is_err(),
            "cross-repo copied signed ledger must be rejected"
        );

        // Tampering with the grant payload in repo_a invalidates the signature.
        let tampered = String::from_utf8(signed_bytes)
            .unwrap()
            .replace("src/**", "**/*");
        std::fs::write(capability_grants_path(repo_a.path()), tampered).unwrap();
        assert!(
            list_active_grants(repo_a_str).is_err(),
            "tampered ledger must fail signature verification"
        );
    }

    #[test]
    fn persisted_grant_revalidation_rejects_excessive_ttl_and_protected_globs() {
        let sk = SigningKey::from_bytes(&[0x42u8; 32]);
        let repo = "/tmp/example-repo";
        let now = 1_700_000_000u64;

        let sign_grants = |grants: Vec<CapabilityGrant>| -> String {
            let signing_bytes =
                envelope_signing_bytes(CAPABILITY_GRANTS_ENVELOPE_VERSION, repo, &grants).unwrap();
            let sig = sk.sign(&signing_bytes);
            let env = CapabilityGrantsEnvelope {
                version: CAPABILITY_GRANTS_ENVELOPE_VERSION,
                repo_root: repo.to_string(),
                grants,
                sig_ed25519_b64: base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()),
            };
            serde_json::to_string(&env).unwrap()
        };

        // TTL exceeding MAX_TTL_SECS must be rejected on read even with valid signature.
        let bad_ttl_json = sign_grants(vec![CapabilityGrant {
            id: "cap-1".into(),
            repo_path: repo.into(),
            granted_by: "op".into(),
            reason: "r".into(),
            path_globs: vec!["src/**".into()],
            argv_prefixes: vec!["touch".into()],
            created_at_epoch_secs: now,
            expires_at_epoch_secs: now + MAX_TTL_SECS + 10,
            created_at: epoch_secs_to_iso8601(now),
            expires_at: epoch_secs_to_iso8601(now + MAX_TTL_SECS + 10),
            ttl_secs: MAX_TTL_SECS + 10,
        }]);
        assert!(verify_and_extract_grants(&bad_ttl_json, repo, &sk).is_err());

        // Protected glob must be rejected on read even with valid signature.
        let bad_glob_json = sign_grants(vec![CapabilityGrant {
            id: "cap-2".into(),
            repo_path: repo.into(),
            granted_by: "op".into(),
            reason: "r".into(),
            path_globs: vec![".git/hooks/*".into()],
            argv_prefixes: vec!["touch".into()],
            created_at_epoch_secs: now,
            expires_at_epoch_secs: now + 60,
            created_at: epoch_secs_to_iso8601(now),
            expires_at: epoch_secs_to_iso8601(now + 60),
            ttl_secs: 60,
        }]);
        assert!(verify_and_extract_grants(&bad_glob_json, repo, &sk).is_err());

        // Missing host key on read fails closed.
        let tmp = tempfile::tempdir().unwrap();
        let missing_key = tmp.path().join("nonexistent.key");
        assert!(load_host_signing_key_at(&missing_key, false).is_err());
    }
}
