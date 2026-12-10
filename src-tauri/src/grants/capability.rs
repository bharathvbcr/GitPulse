//! Local persistent scoped capability grants (`TTL + path-glob + argv-prefix`).
//!
//! Stored in Waylode's host-local configuration directory
//! (`<config_dir>/capability-grants-v1/<repo-hash>.json`, separate from Manvi's
//! read-only `.devcouncil/harness-grants.json` ledger and never read from the
//! repository working tree). Enforces automatic TTL expiration, strict read-time
//! validation, symlink-safe atomic persistence, shell-operator fail-closed argv
//! prefix matching, and strict exclusion of security-protected paths so a
//! wildcard `*` grant can never bypass `.git/hooks/*`, `.mcp.json`, or
//! `.claude/settings*.json`.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use waylode_protocol::oidc::{
    compute_repo_id_sha256, verify_grant_assertion, verify_oidc_jwt, JwkSet,
};

const MAX_TTL_SECS: u64 = 7 * 86_400;
/// Default maximum TTL ceiling for enterprise-governed spaces when not overridden centrally (1 hour).
pub const DEFAULT_ENTERPRISE_MAX_TTL_SECS: u64 = 3_600;
const CAPABILITY_GRANTS_DIR: &str = "capability-grants-v1";

static GRANT_SEQ: AtomicU64 = AtomicU64::new(1);
static GRANTS_IO_LOCK: Mutex<()> = Mutex::new(());

/// Parameters for creating a local scoped capability grant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateGrantRequest {
    pub ttl_secs: u64,
    pub path_globs: Vec<String>,
    pub argv_prefixes: Vec<String>,
    pub reason: String,
    pub granted_by: Option<String>,
}

/// Governance enforcement context for capability grant creation.
#[derive(Debug, Clone)]
pub enum GrantGovernanceContext {
    /// Unattached personal repository: offline local operation with no IdP sign-in required.
    PersonalOffline,
    /// Enterprise-governed Team Space repository: enforces verified OIDC `approver`/`admin`/`owner`
    /// claims, an authority-signed grant assertion JWS, and centrally configured TTL ceilings.
    Enterprise {
        space_id: String,
        repo_id: String,
        jwks: Option<JwkSet>,
        jwks_expires_at: Option<i64>,
        oidc_issuer: Option<String>,
        oidc_audience: Option<String>,
        max_ttl_secs: u64,
        oidc_token: Option<String>,
        grant_assertion_jwt: Option<String>,
        strict_mode: bool,
    },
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
    /// Verified OIDC subject (`sub`) when created in an enterprise-governed space.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc_subject: Option<String>,
    /// Verified Waylode OIDC role (`approver`, `admin`, `owner`) when governed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc_role: Option<String>,
    /// Compact JWS authority signature over this grant when issued in a governed space.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority_signature: Option<String>,
    /// Governing Team Space ID when attached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,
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

fn capability_grants_store_dir() -> Result<PathBuf, String> {
    #[cfg(test)]
    {
        Ok(crate::test_support::hermetic_config_dir().join(CAPABILITY_GRANTS_DIR))
    }
    #[cfg(not(test))]
    {
        crate::tool_config::default_config_dir()
            .map(|dir| dir.join(CAPABILITY_GRANTS_DIR))
            .ok_or_else(|| "cannot resolve Waylode capability grants storage".to_string())
    }
}

fn repo_root_hash(repo_root: &Path) -> String {
    let canon = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf());
    let digest = Sha256::digest(canon.as_os_str().as_encoded_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Host-local path for Waylode's capability grants file keyed by the canonical
/// repository root path. Never reads from or writes into the repository tree.
pub fn capability_grants_path(repo_root: &Path) -> Result<PathBuf, String> {
    let dir = capability_grants_store_dir()?;
    Ok(dir.join(format!("{}.json", repo_root_hash(repo_root))))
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

fn read_grants_raw(repo_root: &Path) -> Result<Vec<CapabilityGrant>, String> {
    let path = capability_grants_path(repo_root)?;
    match crate::ledger::read_checked_state_file(&path, path.parent()) {
        Ok(None) => Ok(Vec::new()),
        Ok(Some(raw)) => {
            if raw.trim().is_empty() {
                return Ok(Vec::new());
            }
            serde_json::from_str::<Vec<CapabilityGrant>>(&raw)
                .map_err(|e| format!("capability grants file is unreadable: {e}"))
        }
        Err(e) => Err(e.to_string()),
    }
}

fn write_grants_atomic(repo_root: &Path, grants: &[CapabilityGrant]) -> Result<(), String> {
    let path = capability_grants_path(repo_root)?;
    let dir = path
        .parent()
        .ok_or_else(|| format!("capability grants path has no parent: {}", path.display()))?;
    if let Ok(meta) = std::fs::symlink_metadata(dir) {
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
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("failed to set 0700 permissions on {}: {e}", dir.display()))?;
    }

    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to overwrite symlinked capability grants file {}",
                path.display()
            ));
        }
    }

    let body = serde_json::to_string_pretty(grants)
        .map_err(|e| format!("failed to serialize capability grants: {e}"))?;
    let options = crate::atomic_file::PrivateWriteOptions {
        create_parent_dir: false,
        ..crate::atomic_file::PrivateWriteOptions::DURABLE
    };
    crate::atomic_file::write_private_atomic(&path, body.as_bytes(), options).map_err(|err| {
        use crate::atomic_file::AtomicWriteError;
        match err {
            AtomicWriteError::MissingParent { path } => {
                format!("capability grants path {} has no parent", path.display())
            }
            AtomicWriteError::CreateDir { path, source } => {
                format!("failed to create {}: {source}", path.display())
            }
            AtomicWriteError::OpenTemp { path, source } => {
                format!(
                    "failed to open temp grants file {}: {source}",
                    path.display()
                )
            }
            AtomicWriteError::WriteOrSync { path, source } => {
                format!(
                    "failed to write temp grants file {}: {source}",
                    path.display()
                )
            }
            AtomicWriteError::Rename { to, source, .. } => {
                format!(
                    "failed to commit capability grants {}: {source}",
                    to.display()
                )
            }
        }
    })?;
    // Pin the committed store file to exactly 0600 regardless of the process
    // umask; the store lives outside the repository but must stay private.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(|e| {
            format!(
                "failed to set 0600 permissions on capability grants {}: {e}",
                path.display()
            )
        })?;
    }
    Ok(())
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
    for win in parts.windows(2) {
        if win[0].eq_ignore_ascii_case(".git")
            && (win[1].eq_ignore_ascii_case("hooks") || win[1].eq_ignore_ascii_case("config"))
        {
            return true;
        }
        if win[0].eq_ignore_ascii_case(".claude") {
            let lower = win[1].to_ascii_lowercase();
            if lower.starts_with("settings") && lower.ends_with(".json") {
                return true;
            }
        }
        if win[0].eq_ignore_ascii_case(".waylode") {
            let lower = win[1].to_ascii_lowercase();
            if lower == "ci.toml"
                || lower == "capability-grants.json"
                || lower.starts_with("hooks.")
            {
                return true;
            }
        }
        if win[0].eq_ignore_ascii_case(".gitpulse") {
            let lower = win[1].to_ascii_lowercase();
            if lower == "ci.toml" || lower.starts_with("hooks.") {
                return true;
            }
        }
        if win[0].eq_ignore_ascii_case(".devcouncil")
            && win[1].eq_ignore_ascii_case("harness-grants.json")
        {
            return true;
        }
    }
    if repo_relative && parts.len() == 1 && parts[0].eq_ignore_ascii_case(".mcp.json") {
        return true;
    }
    for part in parts {
        if matches!(part.as_str(), ".ssh" | ".aws" | ".gnupg" | ".kube") {
            return true;
        }
    }
    for win in parts.windows(2) {
        if win[0].eq_ignore_ascii_case("Library") && win[1].eq_ignore_ascii_case("Keychains") {
            return true;
        }
    }
    false
}

fn is_tilde_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed == "~" || trimmed.starts_with("~/") || trimmed.starts_with("~\\") {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix('~') {
        if let Some((user, _)) = rest.split_once(['/', '\\']) {
            return !user.is_empty()
                && user
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        }
    }
    false
}

/// Resolves symlinks component-by-component (up to 40 hops) and canonicalizes
/// the deepest existing ancestor before re-attaching any nonexistent tail.
/// Returns `None` on symlink loops or if no ancestor can be canonicalized.
fn resolve_canonical_path(path: &Path) -> Option<PathBuf> {
    let mut cur = PathBuf::new();
    let mut remaining: Vec<std::ffi::OsString> = path
        .components()
        .filter_map(|c| match c {
            Component::RootDir => {
                cur.push(std::path::MAIN_SEPARATOR_STR);
                None
            }
            Component::Prefix(p) => {
                cur.push(p.as_os_str());
                None
            }
            Component::CurDir => None,
            Component::ParentDir => Some(std::ffi::OsString::from("..")),
            Component::Normal(s) => Some(s.to_os_string()),
        })
        .collect();
    remaining.reverse();

    let mut hops = 0usize;
    while let Some(seg) = remaining.pop() {
        if seg == ".." {
            cur.pop();
            continue;
        }
        cur.push(&seg);
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                if hops >= 40 {
                    return None;
                }
                let target = std::fs::read_link(&cur).ok()?;
                hops += 1;
                if target.is_absolute() {
                    cur = PathBuf::new();
                } else {
                    cur.pop();
                }
                let mut expanded: Vec<std::ffi::OsString> = target
                    .components()
                    .filter_map(|c| match c {
                        Component::RootDir => {
                            cur.push(std::path::MAIN_SEPARATOR_STR);
                            None
                        }
                        Component::Prefix(p) => {
                            cur.push(p.as_os_str());
                            None
                        }
                        Component::CurDir => None,
                        Component::ParentDir => Some(std::ffi::OsString::from("..")),
                        Component::Normal(s) => Some(s.to_os_string()),
                    })
                    .collect();
                expanded.reverse();
                remaining.extend(expanded);
            }
        }
    }

    let mut tail = Vec::new();
    let mut probe = cur;
    loop {
        if let Ok(canon) = probe.canonicalize() {
            let mut resolved = canon;
            for seg in tail.into_iter().rev() {
                resolved.push(seg);
            }
            return Some(resolved);
        }
        let name = probe.file_name()?.to_os_string();
        tail.push(name);
        if !probe.pop() {
            return None;
        }
    }
}

/// Returns true when `candidate` names a protected configuration, hook,
/// grant-ledger, credential, or repo-escaping path that no capability grant may cover.
pub fn is_protected_path(repo_root: &Path, candidate: &str) -> bool {
    let normalized = normalize_slash_path(candidate);
    if normalized.is_empty() {
        return false;
    }
    if is_tilde_path(&normalized) {
        return true;
    }

    let canon_repo = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf());
    let path = Path::new(&normalized);

    if !path.is_absolute() {
        let Some(parts) = clean_relative_components(&normalized) else {
            // Escapes repo root via `..`: treat as non-grantable/protected.
            return true;
        };
        if components_are_protected(&parts, true) {
            return true;
        }
        let joined = canon_repo.join(&normalized);
        let Some(resolved) = resolve_canonical_path(&joined) else {
            return true;
        };
        if let Ok(rel) = resolved.strip_prefix(&canon_repo) {
            let rel_parts: Vec<String> = rel
                .components()
                .filter_map(|c| match c {
                    Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect();
            return components_are_protected(&rel_parts, true);
        }
        return true;
    }

    let Some(resolved) = resolve_canonical_path(path) else {
        return true;
    };
    if let Ok(rel) = resolved.strip_prefix(&canon_repo) {
        let rel_parts: Vec<String> = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        return components_are_protected(&rel_parts, true);
    }
    true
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
        if lower == ".git" || lower == ".claude" || lower == ".waylode" || lower == ".gitpulse" {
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
                '$' | '*' | '?' | '[' | ']' | '{' | '}' | '~' => return None,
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

/// Validates a persisted capability grant read from disk against canonical
/// repository binding, non-empty scope, TTL bounds, path-protection rules, and
/// simple-command argv-prefix rules.
fn validate_persisted_grant(grant: &CapabilityGrant, repo_root: &Path, now_secs: u64) -> bool {
    if grant.id.trim().is_empty() {
        return false;
    }
    if grant.repo_path != repo_root.to_string_lossy() {
        return false;
    }
    if grant.ttl_secs == 0 || grant.ttl_secs > MAX_TTL_SECS {
        return false;
    }
    let Some(span) = grant
        .expires_at_epoch_secs
        .checked_sub(grant.created_at_epoch_secs)
    else {
        return false;
    };
    if span == 0 || span > MAX_TTL_SECS || span != grant.ttl_secs {
        return false;
    }
    if grant.expires_at_epoch_secs > now_secs.saturating_add(MAX_TTL_SECS) {
        return false;
    }
    if grant.path_globs.is_empty() && grant.argv_prefixes.is_empty() {
        return false;
    }
    for glob in &grant.path_globs {
        if validate_path_glob(glob).is_err() {
            return false;
        }
    }
    for prefix in &grant.argv_prefixes {
        let trimmed = prefix.trim();
        if trimmed.is_empty() || tokenize_simple_command(trimmed).is_none() {
            return false;
        }
    }
    true
}

/// Creates and persists a new scoped capability grant for an unattached personal
/// repository (`GrantGovernanceContext::PersonalOffline`).
pub fn create_grant(
    repo_path: &str,
    request: CreateGrantRequest,
) -> Result<CapabilityGrant, String> {
    create_grant_at(repo_path, request, now_epoch_secs())
}

/// Creates and persists a new scoped capability grant under an explicit
/// [`GrantGovernanceContext`], enforcing OIDC `approver`/`admin`/`owner` claims,
/// authority-signed grant tokens, and centrally configured TTL ceilings for
/// enterprise-governed spaces while keeping personal repos functional offline.
pub fn create_governed_grant(
    repo_path: &str,
    request: CreateGrantRequest,
    governance: &GrantGovernanceContext,
) -> Result<CapabilityGrant, String> {
    create_grant_at_with_governance(repo_path, request, governance, now_epoch_secs())
}

pub(crate) fn create_grant_at(
    repo_path: &str,
    request: CreateGrantRequest,
    now_secs: u64,
) -> Result<CapabilityGrant, String> {
    create_grant_at_with_governance(
        repo_path,
        request,
        &GrantGovernanceContext::PersonalOffline,
        now_secs,
    )
}

pub fn create_grant_at_with_governance(
    repo_path: &str,
    request: CreateGrantRequest,
    governance: &GrantGovernanceContext,
    now_secs: u64,
) -> Result<CapabilityGrant, String> {
    let effective_max_ttl = match governance {
        GrantGovernanceContext::PersonalOffline => MAX_TTL_SECS,
        GrantGovernanceContext::Enterprise { max_ttl_secs, .. } => {
            (*max_ttl_secs).clamp(1, MAX_TTL_SECS)
        }
    };
    if request.ttl_secs == 0 || request.ttl_secs > effective_max_ttl {
        return Err(format!(
            "ttl_secs must be between 1 and {effective_max_ttl} seconds"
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
    let now_i64 = i64::try_from(now_secs).unwrap_or(i64::MAX);

    let (granted_by, oidc_subject, oidc_role, authority_signature, space_id) = match governance {
        GrantGovernanceContext::PersonalOffline => (
            request
                .granted_by
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("local-user")
                .to_string(),
            None,
            None,
            None,
            None,
        ),
        GrantGovernanceContext::Enterprise {
            space_id,
            repo_id,
            jwks,
            jwks_expires_at,
            oidc_issuer,
            oidc_audience,
            max_ttl_secs,
            oidc_token,
            grant_assertion_jwt,
            strict_mode,
        } => {
            let jwks = jwks.as_ref().ok_or_else(|| {
                "enterprise space requires cached JWKS to verify OIDC capability grants".to_string()
            })?;
            if let Some(exp) = jwks_expires_at {
                if now_i64 >= *exp {
                    return Err(
                        "cached JWKS has expired; refresh governance keys before issuing grants"
                            .to_string(),
                    );
                }
            }
            let issuer = oidc_issuer
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| "enterprise OIDC issuer is not configured".to_string())?;
            let audience = oidc_audience
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| "enterprise OIDC audience is not configured".to_string())?;

            // 1. Verify caller's OIDC role claim (strictly ignoring any untrusted `granted_by`).
            let token = oidc_token.as_deref().ok_or_else(|| {
                "OIDC identity token is required to create capability grants in a governed space"
                    .to_string()
            })?;
            let claims = verify_oidc_jwt(token, jwks, issuer, audience, now_i64)
                .map_err(|e| format!("OIDC token verification failed: {e}"))?;
            let caller_role = claims.waylode_role.ok_or_else(|| {
                "OIDC token does not include a verified Waylode role claim".to_string()
            })?;
            if !caller_role.can_approve() {
                return Err(format!(
                    "OIDC role '{caller_role}' is not authorized to create capability grants (requires approver, admin, or owner)"
                ));
            }

            // 2. Verify authority-signed grant assertion binding space, repo_id, TTL ceiling, and subject.
            let expected_repo_id = if repo_id.trim().is_empty() {
                compute_repo_id_sha256(&repo_root.to_string_lossy())
            } else {
                repo_id.clone()
            };
            let assertion_sig = match grant_assertion_jwt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(assertion_jwt) => {
                    let verified = verify_grant_assertion(
                        assertion_jwt,
                        jwks,
                        space_id,
                        &expected_repo_id,
                        *max_ttl_secs,
                        now_i64,
                    )
                    .map_err(|e| format!("authority grant assertion verification failed: {e}"))?;
                    if !verified.granter_sub.eq_ignore_ascii_case(&claims.sub) {
                        return Err(
                            "authority grant assertion granter_sub does not match caller OIDC subject"
                                .to_string(),
                        );
                    }
                    if verified.ttl_secs != request.ttl_secs {
                        return Err(
                            "authority grant assertion ttl_secs does not match requested TTL"
                                .to_string(),
                        );
                    }
                    Some(assertion_jwt.to_string())
                }
                None => {
                    if *strict_mode {
                        return Err(
                            "strict enterprise space requires an authority-signed grant assertion token"
                                .to_string(),
                        );
                    }
                    return Err(
                        "governed space requires an authority-signed capability grant assertion"
                            .to_string(),
                    );
                }
            };

            (
                claims.sub.clone(),
                Some(claims.sub),
                Some(caller_role.as_str().to_string()),
                assertion_sig,
                Some(space_id.clone()),
            )
        }
    };

    let _guard = GRANTS_IO_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut grants = read_grants_raw(&repo_root)?;
    // Prune expired or invalid entries on write so the local ledger stays compact.
    grants.retain(|g| {
        g.expires_at_epoch_secs > now_secs && validate_persisted_grant(g, &repo_root, now_secs)
    });

    let seq = GRANT_SEQ.fetch_add(1, Ordering::Relaxed);
    let id = format!("cap-{now_secs}-{seq}");
    let expires = now_secs.saturating_add(request.ttl_secs);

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
        oidc_subject,
        oidc_role,
        authority_signature,
        space_id,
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
        .filter(|g| {
            g.expires_at_epoch_secs > now_secs && validate_persisted_grant(g, &repo_root, now_secs)
        })
        .collect())
}

fn resolve_working_dir_relative(
    repo_root: &Path,
    working_dir: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(raw) = working_dir.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if is_tilde_path(raw) {
        return Err(format!("working_dir `{raw}` is outside repository root"));
    }
    let canon_repo = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf());
    let p = Path::new(raw);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        canon_repo.join(p)
    };
    let resolved = resolve_canonical_path(&abs)
        .ok_or_else(|| format!("working_dir `{raw}` is outside repository root"))?;
    if resolved == canon_repo {
        return Ok(None);
    }
    let rel = resolved
        .strip_prefix(&canon_repo)
        .map_err(|_| format!("working_dir `{raw}` is outside repository root"))?;
    Ok(Some(normalize_slash_path(&rel.to_string_lossy())))
}

fn push_candidate_if_pathlike(
    out: &mut Vec<String>,
    candidate: &str,
    repo_root: &Path,
    effective_dir: &Path,
    allow_existing_bare: bool,
) {
    let norm = normalize_slash_path(candidate);
    if norm.is_empty() {
        return;
    }
    let is_prot = is_protected_path(repo_root, &norm)
        || (!Path::new(&norm).is_absolute()
            && effective_dir != repo_root
            && is_protected_path(repo_root, &effective_dir.join(&norm).to_string_lossy()));
    if is_prot
        || norm.contains('/')
        || norm.starts_with('.')
        || is_tilde_path(&norm)
        || (allow_existing_bare
            && (repo_root.join(&norm).exists() || effective_dir.join(&norm).exists()))
    {
        out.push(norm);
    }
}

fn extract_path_candidates(
    tokens: &[String],
    repo_root: &Path,
    effective_dir: &Path,
) -> Vec<String> {
    let mut out = Vec::new();
    for (idx, tok) in tokens.iter().enumerate() {
        if idx == 0 && !tok.contains('/') && !tok.contains('\\') {
            continue;
        }
        if let Some((_, rhs)) = tok.split_once('=') {
            let candidate = if tok.starts_with('-') {
                rhs
            } else {
                tok.as_str()
            };
            push_candidate_if_pathlike(&mut out, candidate, repo_root, effective_dir, true);
            continue;
        }
        if tok.starts_with("--") || tok == "-" {
            continue;
        }
        if tok.starts_with('-') {
            // Inspect attached short-flag operands such as `-t.git/hooks`,
            // `-o.git/config`, `-rt.git/hooks`, or `-tescape_dir`.
            let bytes = tok.as_bytes();
            let mut i = 1usize;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
                if i >= bytes.len() {
                    break;
                }
                let suffix = &tok[i..];
                let norm = normalize_slash_path(suffix);
                if norm.is_empty() {
                    continue;
                }
                let is_prot = is_protected_path(repo_root, &norm)
                    || (!Path::new(&norm).is_absolute()
                        && effective_dir != repo_root
                        && is_protected_path(
                            repo_root,
                            &effective_dir.join(&norm).to_string_lossy(),
                        ));
                let pathlike = if i == 2 {
                    norm.contains('/') || norm.starts_with('.') || is_tilde_path(&norm)
                } else {
                    norm.starts_with('/') || norm.starts_with('.') || is_tilde_path(&norm)
                };
                if is_prot || pathlike {
                    out.push(norm);
                }
            }
            continue;
        }
        push_candidate_if_pathlike(&mut out, tok.as_str(), repo_root, effective_dir, true);
    }
    out
}

fn to_repo_relative(repo_root: &Path, effective_dir: &Path, candidate: &str) -> Option<String> {
    let normalized = normalize_slash_path(candidate);
    if normalized.is_empty() || is_tilde_path(&normalized) {
        return None;
    }
    let canon_repo = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf());
    let p = Path::new(&normalized);
    let target = if !p.is_absolute() {
        if effective_dir == repo_root {
            clean_relative_components(&normalized)?;
            canon_repo.join(&normalized)
        } else {
            effective_dir.join(&normalized)
        }
    } else {
        p.to_path_buf()
    };
    let resolved = resolve_canonical_path(&target)?;
    let rel = resolved.strip_prefix(&canon_repo).ok()?;
    Some(normalize_slash_path(&rel.to_string_lossy()))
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
    let wd_rel = match resolve_working_dir_relative(&repo_root, working_dir) {
        Ok(rel) => rel,
        Err(_) => return Ok(None),
    };
    let effective_dir = wd_rel
        .as_deref()
        .map(|rel| repo_root.join(rel))
        .unwrap_or_else(|| repo_root.clone());

    let path_candidates = extract_path_candidates(&cmd_tokens, &repo_root, &effective_dir);
    for cand in &path_candidates {
        if is_protected_path(&repo_root, cand) {
            return Ok(None);
        }
        if !Path::new(cand).is_absolute()
            && effective_dir != repo_root
            && is_protected_path(&repo_root, &effective_dir.join(cand).to_string_lossy())
        {
            return Ok(None);
        }
    }

    let mut targets: Vec<String> = Vec::new();
    for cand in &path_candidates {
        let Some(rel) = to_repo_relative(&repo_root, &effective_dir, cand) else {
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
        if !validate_persisted_grant(&grant, &repo_root, now_secs) {
            continue;
        }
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
    fn host_local_store_enforces_permissions_and_refuses_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let repo = temp_repo();
        let repo_str = repo.path().to_str().unwrap();
        let canon_repo = validate_repo_root(repo_str).unwrap();

        let grant = create_grant_at(
            repo_str,
            CreateGrantRequest {
                ttl_secs: 60,
                path_globs: vec!["src/**".into()],
                argv_prefixes: vec![],
                reason: "permissions check".into(),
                granted_by: None,
            },
            1_700_000_000,
        )
        .expect("create_grant");
        assert!(!repo
            .path()
            .join(".waylode")
            .join("capability-grants.json")
            .exists());

        let store_path = capability_grants_path(&canon_repo).unwrap();
        assert!(store_path.exists());
        let dir_mode = std::fs::metadata(store_path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = std::fs::metadata(&store_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
        assert!(revoke_grant(repo_str, &grant.id).unwrap());

        // Replace the host-local grant file with a symlink and verify both
        // reads and writes refuse it.
        std::fs::remove_file(&store_path).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("evil.json");
        std::fs::write(&outside_file, "[]").unwrap();
        symlink(&outside_file, &store_path).unwrap();

        assert!(list_active_grants_at(repo_str, 1_700_000_010).is_err());
        assert!(create_grant_at(
            repo_str,
            CreateGrantRequest {
                ttl_secs: 60,
                path_globs: vec!["src/**".into()],
                argv_prefixes: vec![],
                reason: "symlink attack".into(),
                granted_by: None,
            },
            1_700_000_010,
        )
        .is_err());
        let _ = std::fs::remove_file(&store_path);
    }

    #[test]
    fn repo_local_capability_grants_file_is_never_honored() {
        let repo = temp_repo();
        let repo_str = repo.path().to_str().unwrap();
        let canon_repo = validate_repo_root(repo_str).unwrap();

        let repo_waylode = repo.path().join(".waylode");
        std::fs::create_dir_all(&repo_waylode).unwrap();
        let forged = vec![CapabilityGrant {
            id: "forged-repo-local".into(),
            repo_path: canon_repo.to_string_lossy().into_owned(),
            granted_by: "attacker".into(),
            reason: "repo-planted grant".into(),
            path_globs: vec!["**/*".into()],
            argv_prefixes: vec!["git".into()],
            created_at_epoch_secs: 1_700_000_000,
            expires_at_epoch_secs: 1_700_000_060,
            created_at: epoch_secs_to_iso8601(1_700_000_000),
            expires_at: epoch_secs_to_iso8601(1_700_000_060),
            ttl_secs: 60,
            oidc_subject: None,
            oidc_role: None,
            authority_signature: None,
            space_id: None,
        }];
        std::fs::write(
            repo_waylode.join("capability-grants.json"),
            serde_json::to_string_pretty(&forged).unwrap(),
        )
        .unwrap();

        assert!(list_active_grants_at(repo_str, 1_700_000_010)
            .unwrap()
            .is_empty());
        assert!(
            check_grant_match_at(repo_str, "git status", None, 1_700_000_010)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn forged_host_local_grants_fail_read_validation() {
        let repo = temp_repo();
        let repo_str = repo.path().to_str().unwrap();
        let canon_repo = validate_repo_root(repo_str).unwrap();
        let now = 1_700_000_010u64;

        let valid_template = || CapabilityGrant {
            id: "forged-id".into(),
            repo_path: canon_repo.to_string_lossy().into_owned(),
            granted_by: "human".into(),
            reason: "test".into(),
            path_globs: vec!["**/*".into()],
            argv_prefixes: vec!["git".into()],
            created_at_epoch_secs: 1_700_000_000,
            expires_at_epoch_secs: 1_700_000_060,
            created_at: epoch_secs_to_iso8601(1_700_000_000),
            expires_at: epoch_secs_to_iso8601(1_700_000_060),
            ttl_secs: 60,
            oidc_subject: None,
            oidc_role: None,
            authority_signature: None,
            space_id: None,
        };

        let mut empty_scope = valid_template();
        empty_scope.id = "empty-scope".into();
        empty_scope.path_globs.clear();
        empty_scope.argv_prefixes.clear();

        let mut wrong_repo = valid_template();
        wrong_repo.id = "wrong-repo".into();
        wrong_repo.repo_path = "/some/unrelated/repo".into();

        let mut excessive_ttl = valid_template();
        excessive_ttl.id = "excessive-ttl".into();
        excessive_ttl.ttl_secs = MAX_TTL_SECS + 1;
        excessive_ttl.expires_at_epoch_secs =
            excessive_ttl.created_at_epoch_secs + MAX_TTL_SECS + 1;

        let mut excessive_span = valid_template();
        excessive_span.id = "excessive-span".into();
        excessive_span.ttl_secs = 60;
        excessive_span.expires_at_epoch_secs =
            excessive_span.created_at_epoch_secs + MAX_TTL_SECS + 10;

        let mut zero_ttl = valid_template();
        zero_ttl.id = "zero-ttl".into();
        zero_ttl.ttl_secs = 0;

        let mut future_dated = valid_template();
        future_dated.id = "future-dated".into();
        future_dated.created_at_epoch_secs = now + MAX_TTL_SECS + 100;
        future_dated.expires_at_epoch_secs = future_dated.created_at_epoch_secs + 60;
        future_dated.ttl_secs = 60;

        let mut protected_glob = valid_template();
        protected_glob.id = "protected-glob".into();
        protected_glob.path_globs = vec![".git/hooks/*".into()];

        let mut shell_chain_prefix = valid_template();
        shell_chain_prefix.id = "shell-chain-prefix".into();
        shell_chain_prefix.argv_prefixes = vec!["git status; whoami".into()];

        let mut empty_prefix = valid_template();
        empty_prefix.id = "empty-prefix".into();
        empty_prefix.path_globs.clear();
        empty_prefix.argv_prefixes = vec!["   ".into()];

        let forged_grants = vec![
            empty_scope,
            wrong_repo,
            excessive_ttl,
            excessive_span,
            zero_ttl,
            future_dated,
            protected_glob,
            shell_chain_prefix,
            empty_prefix,
        ];
        write_grants_atomic(&canon_repo, &forged_grants).unwrap();

        assert!(list_active_grants_at(repo_str, now).unwrap().is_empty());
        assert!(check_grant_match_at(repo_str, "git status", None, now)
            .unwrap()
            .is_none());
    }

    #[test]
    fn enterprise_governed_grant_enforces_oidc_role_authority_signature_and_ttl_ceiling() {
        use ed25519_dalek::SigningKey;
        use waylode_protocol::oidc::{
            sign_ed25519_jws, Jwk, OidcClaims, SignedGrantAssertion, WaylodeRole,
        };

        let repo = temp_repo();
        let repo_str = repo.path().to_str().unwrap();
        let canon = validate_repo_root(repo_str).unwrap();
        let repo_id = compute_repo_id_sha256(&canon.to_string_lossy());

        let sk = SigningKey::from_bytes(&[77u8; 32]);
        let jwks = JwkSet {
            keys: vec![Jwk::from_ed25519_public_bytes(
                "gov-kid-1",
                sk.verifying_key().as_bytes(),
            )],
        };
        let now: u64 = 1_800_000_000;
        let now_i64 = now as i64;

        let dev_claims = OidcClaims {
            iss: "https://idp.example.com".into(),
            sub: "oidc|dev-1".into(),
            aud: "waylode-desktop".into(),
            exp: now_i64 + 300,
            iat: now_i64 - 5,
            nbf: None,
            email: None,
            groups: vec!["devs".into()],
            waylode_role: Some(WaylodeRole::Developer),
            space_id: Some("sp_ent".into()),
            amr: vec![],
            jti: None,
        };
        let dev_jwt = sign_ed25519_jws(&sk, "gov-kid-1", "JWT", &dev_claims).unwrap();

        let approver_claims = OidcClaims {
            sub: "oidc|approver-1".into(),
            waylode_role: Some(WaylodeRole::Approver),
            ..dev_claims
        };
        let approver_jwt = sign_ed25519_jws(&sk, "gov-kid-1", "JWT", &approver_claims).unwrap();

        let assertion = SignedGrantAssertion {
            space_id: "sp_ent".into(),
            repo_id: repo_id.clone(),
            granter_sub: "oidc|approver-1".into(),
            granter_role: WaylodeRole::Approver,
            ttl_secs: 600,
            max_ttl_secs: 900,
            path_globs: vec!["scripts/**".into()],
            argv_prefixes: vec!["./scripts/build.sh".into()],
            reason: "build override".into(),
            nonce: "gr-1".into(),
            iat: now_i64 - 5,
            exp: now_i64 + 120,
        };
        let assertion_jwt =
            sign_ed25519_jws(&sk, "gov-kid-1", "waylode-grant-assertion+jwt", &assertion).unwrap();

        let base_req = CreateGrantRequest {
            ttl_secs: 600,
            path_globs: vec!["scripts/**".into()],
            argv_prefixes: vec!["./scripts/build.sh".into()],
            reason: "build override".into(),
            // Untrusted spoofed granted_by must be ignored in enterprise spaces!
            granted_by: Some("spoofed-admin".into()),
        };

        // 1. Developer role is rejected.
        let dev_ctx = GrantGovernanceContext::Enterprise {
            space_id: "sp_ent".into(),
            repo_id: repo_id.clone(),
            jwks: Some(jwks.clone()),
            jwks_expires_at: Some(now_i64 + 3600),
            oidc_issuer: Some("https://idp.example.com".into()),
            oidc_audience: Some("waylode-desktop".into()),
            max_ttl_secs: 900,
            oidc_token: Some(dev_jwt),
            grant_assertion_jwt: Some(assertion_jwt.clone()),
            strict_mode: true,
        };
        assert!(
            create_grant_at_with_governance(repo_str, base_req.clone(), &dev_ctx, now).is_err()
        );

        // 2. TTL exceeding centrally configured ceiling (900s) is rejected.
        let mut over_ttl_req = base_req.clone();
        over_ttl_req.ttl_secs = 1800;
        let ok_ctx = GrantGovernanceContext::Enterprise {
            space_id: "sp_ent".into(),
            repo_id: repo_id.clone(),
            jwks: Some(jwks),
            jwks_expires_at: Some(now_i64 + 3600),
            oidc_issuer: Some("https://idp.example.com".into()),
            oidc_audience: Some("waylode-desktop".into()),
            max_ttl_secs: 900,
            oidc_token: Some(approver_jwt),
            grant_assertion_jwt: Some(assertion_jwt.clone()),
            strict_mode: true,
        };
        assert!(create_grant_at_with_governance(repo_str, over_ttl_req, &ok_ctx, now).is_err());

        // 3. Valid approver OIDC claim + authority assertion persists verified OIDC subject & signature.
        let grant = create_grant_at_with_governance(repo_str, base_req, &ok_ctx, now).unwrap();
        assert_eq!(grant.granted_by, "oidc|approver-1");
        assert_eq!(grant.oidc_subject.as_deref(), Some("oidc|approver-1"));
        assert_eq!(grant.oidc_role.as_deref(), Some("approver"));
        assert_eq!(
            grant.authority_signature.as_deref(),
            Some(assertion_jwt.as_str())
        );
        assert_eq!(grant.space_id.as_deref(), Some("sp_ent"));
    }

    #[test]
    fn grant_parsing_and_path_containment_reject_all_bypass_vectors() {
        let repo = temp_repo();
        let repo_str = repo.path().to_str().unwrap().to_string();
        std::fs::create_dir_all(repo.path().join("src")).unwrap();
        std::fs::write(repo.path().join("marker.txt"), "ok").unwrap();

        create_grant_at(
            &repo_str,
            CreateGrantRequest {
                ttl_secs: 300,
                path_globs: vec!["**/*".into()],
                argv_prefixes: vec!["cp".into(), "cargo test".into(), "git status".into()],
                reason: "regression test".into(),
                granted_by: Some("tester".into()),
            },
            1_700_000_000,
        )
        .expect("create grant");

        // Control: direct protected target must return Ok(None).
        assert!(check_grant_match_at(
            &repo_str,
            "cp marker.txt .git/hooks/canary",
            None,
            1_700_000_010
        )
        .unwrap()
        .is_none());

        // Shell globs, brace expansions, attached short flags, tilde paths, and subdir escapes.
        for (cmd, wd) in [
            ("cp marker.txt .git/hook[s]/canary", None),
            ("cp marker.txt .waylode/capability-grants.jso?", None),
            ("cp marker.txt .git/{hooks,info}/canary", None),
            ("cp marker.txt .git/hooks/*", None),
            ("cp -t.git/hooks marker.txt", None),
            ("cp -rt.git/hooks marker.txt", None),
            ("cp -o.git/config marker.txt", None),
            ("cp marker.txt ~/canary.txt", None),
            ("cp marker.txt '~/canary.txt'", None),
            ("cp marker.txt ~", None),
            ("cp marker.txt hooks/canary", Some(".git")),
        ] {
            assert!(
                check_grant_match_at(&repo_str, cmd, wd, 1_700_000_010)
                    .unwrap()
                    .is_none(),
                "bypass unexpectedly matched grant: cmd={cmd:?} wd={wd:?}"
            );
        }

        // Legitimate repo-internal commands with literal flags must still match.
        for (cmd, wd) in [
            ("cp -r src/a src/b", None),
            ("cp marker.txt src/out.txt", None),
            ("cargo test --lib", None),
            ("git status -s", None),
        ] {
            assert!(
                check_grant_match_at(&repo_str, cmd, wd, 1_700_000_010)
                    .unwrap()
                    .is_some(),
                "legitimate command failed to match grant: cmd={cmd:?} wd={wd:?}"
            );
        }

        // Symlink confinement checks (Unix).
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let outside = tempfile::tempdir().unwrap();
            let escape_dir = repo.path().join("escape_dir");
            symlink(outside.path(), &escape_dir).unwrap();
            let abs_escape_wd = escape_dir.to_string_lossy().into_owned();
            let abs_escape_child_wd = escape_dir.join("new_sub").to_string_lossy().into_owned();
            let abs_escape_file = escape_dir
                .join("new_sub/file.txt")
                .to_string_lossy()
                .into_owned();
            let abs_cp_cmd = format!("cp marker.txt {abs_escape_file}");

            for (cmd, wd) in [
                ("cp marker.txt out.txt", Some(abs_escape_wd.as_str())),
                ("cp marker.txt out.txt", Some(abs_escape_child_wd.as_str())),
                ("cp marker.txt out.txt", Some("escape_dir")),
                ("cp marker.txt escape_dir/new_sub/file.txt", None),
                ("cp -tescape_dir marker.txt", None),
                (abs_cp_cmd.as_str(), None),
            ] {
                assert!(
                    check_grant_match_at(&repo_str, cmd, wd, 1_700_000_010)
                        .unwrap()
                        .is_none(),
                    "symlink bypass unexpectedly matched grant: cmd={cmd:?} wd={wd:?}"
                );
            }
        }
    }
}
