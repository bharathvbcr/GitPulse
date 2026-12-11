//! Local persistent scoped capability grants (`TTL + path-glob + argv-prefix`).
//!
//! Stored in `<repo>/.waylode/capability-grants.json` (separate from Manvi's
//! read-only `.devcouncil/harness-grants.json` ledger). Enforces automatic TTL
//! expiration, symlink-safe atomic persistence, shell-operator fail-closed
//! argv prefix matching, and strict exclusion of security-protected paths so a
//! wildcard `*` grant can never bypass `.git/hooks/*`, `.mcp.json`, or
//! `.claude/settings*.json`.

use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_TTL_SECS: u64 = 7 * 86_400;

static GRANT_SEQ: AtomicU64 = AtomicU64::new(1);
static GRANTS_IO_LOCK: Mutex<()> = Mutex::new(());

/// Scope of terminal sessions a `terminal_teardown` capability grant covers.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TerminalTeardownScope {
    /// Only non-owned agent sessions whose canonical `repo_path` equals the
    /// caller's canonical worktree root.
    WorktreeOnly,
    /// Non-owned agent sessions across any worktree in the same Git repository
    /// family.
    RepoFamily,
}

/// Optional terminal-teardown capability carried by a [`CapabilityGrant`].
///
/// Human-opened shell tabs (`parent_session_id.is_none() && launcher == "shell"`)
/// are always hard-excluded regardless of `scope` or `allow_force_busy`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TerminalTeardownGrant {
    pub scope: TerminalTeardownScope,
    #[serde(default)]
    pub allow_force_busy: bool,
}

/// Match details returned when an active grant authorizes cross-session
/// terminal teardown.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TerminalTeardownGrantMatch {
    pub grant_id: String,
    pub granted_by: String,
    pub reason: String,
    pub scope: TerminalTeardownScope,
    pub allow_force_busy: bool,
    pub expires_at_epoch_secs: u64,
    pub expires_at: String,
}

/// Parameters for creating a local scoped capability grant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateGrantRequest {
    pub ttl_secs: u64,
    #[serde(default)]
    pub path_globs: Vec<String>,
    #[serde(default)]
    pub argv_prefixes: Vec<String>,
    pub reason: String,
    pub granted_by: Option<String>,
    #[serde(default)]
    pub terminal_teardown: Option<TerminalTeardownGrant>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_teardown: Option<TerminalTeardownGrant>,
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

fn read_grants_raw(repo_root: &Path) -> Result<Vec<CapabilityGrant>, String> {
    let path = capability_grants_path(repo_root);
    match crate::ledger::read_checked_state_file(&path, Some(repo_root)) {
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
    let dir = repo_root.join(".waylode");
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

    let path = capability_grants_path(repo_root);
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

/// Returns true when `candidate` names a protected configuration, hook,
/// grant-ledger, or credential path that no capability grant may cover.
pub fn is_protected_path(repo_root: &Path, candidate: &str) -> bool {
    let normalized = normalize_slash_path(candidate);
    if normalized.is_empty() {
        return false;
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

    let path = Path::new(&normalized);
    if !path.is_absolute() {
        let Some(parts) = clean_relative_components(&normalized) else {
            // Escapes repo root via `..`: treat as non-grantable/protected.
            return true;
        };
        if components_are_protected(&parts, true) {
            return true;
        }
        let joined = repo_root.join(&normalized);
        if let Ok(canon) = joined.canonicalize() {
            if let Ok(rel) = canon.strip_prefix(repo_root) {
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
        return false;
    }

    if let Ok(rel) = path.strip_prefix(repo_root) {
        let rel_parts: Vec<String> = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        if components_are_protected(&rel_parts, true) {
            return true;
        }
    }
    let abs_parts: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    components_are_protected(&abs_parts, false)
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
    if normalized_globs.is_empty()
        && normalized_prefixes.is_empty()
        && request.terminal_teardown.is_none()
    {
        return Err(
            "capability grant must specify at least one path_glob, argv_prefix, or terminal_teardown scope"
                .into(),
        );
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
        terminal_teardown: request.terminal_teardown,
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

fn resolve_working_dir_relative(
    repo_root: &Path,
    working_dir: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(raw) = working_dir.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let p = Path::new(raw);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        repo_root.join(p)
    };
    let resolved = abs.canonicalize().unwrap_or_else(|_| abs.clone());
    if resolved == repo_root {
        return Ok(None);
    }
    let rel = resolved
        .strip_prefix(repo_root)
        .or_else(|_| abs.strip_prefix(repo_root))
        .map_err(|_| format!("working_dir `{raw}` is outside repository root"))?;
    Ok(Some(normalize_slash_path(&rel.to_string_lossy())))
}

fn extract_path_candidates(tokens: &[String], repo_root: &Path) -> Vec<String> {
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
            continue;
        } else {
            tok.as_str()
        };
        let norm = normalize_slash_path(candidate);
        if norm.is_empty() {
            continue;
        }
        if is_protected_path(repo_root, &norm)
            || norm.contains('/')
            || norm.starts_with('.')
            || repo_root.join(&norm).exists()
        {
            out.push(norm);
        }
    }
    out
}

fn to_repo_relative(repo_root: &Path, candidate: &str) -> Option<String> {
    let p = Path::new(candidate);
    if !p.is_absolute() {
        let parts = clean_relative_components(candidate)?;
        return Some(parts.join("/"));
    }
    let rel = p.strip_prefix(repo_root).ok()?;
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
    let path_candidates = extract_path_candidates(&cmd_tokens, &repo_root);
    for cand in &path_candidates {
        if is_protected_path(&repo_root, cand) {
            return Ok(None);
        }
    }

    let wd_rel = match resolve_working_dir_relative(&repo_root, working_dir) {
        Ok(rel) => rel,
        Err(_) => return Ok(None),
    };

    let mut targets: Vec<String> = Vec::new();
    for cand in &path_candidates {
        let Some(rel) = to_repo_relative(&repo_root, cand) else {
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
        if grant.path_globs.is_empty() && grant.argv_prefixes.is_empty() {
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

fn canonical_path_buf(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn same_git_repo_family(a: &Path, b: &Path) -> bool {
    if canonical_path_buf(a) == canonical_path_buf(b) {
        return true;
    }
    let common = |p: &Path| {
        crate::engine::git_cli::resolve_git_common_dir(p)
            .ok()
            .map(|c| canonical_path_buf(&c))
    };
    match (common(a), common(b)) {
        (Some(ca), Some(cb)) => ca == cb,
        _ => false,
    }
}

/// Checks whether an active, unexpired `terminal_teardown` capability grant
/// authorizes closing a non-owned agent terminal in `target_repo_path` on
/// behalf of a caller in `caller_repo_path`.
///
/// Fails closed (returns `Ok(None)`) when no active grant covers the target
/// worktree/family or when `require_force_busy` is `true` and the matching
/// grant does not set `allow_force_busy: true`.
pub fn check_terminal_teardown_grant(
    caller_repo_path: &str,
    target_repo_path: &str,
    require_force_busy: bool,
) -> Result<Option<TerminalTeardownGrantMatch>, String> {
    check_terminal_teardown_grant_at(
        caller_repo_path,
        target_repo_path,
        require_force_busy,
        now_epoch_secs(),
    )
}

pub(crate) fn check_terminal_teardown_grant_at(
    caller_repo_path: &str,
    target_repo_path: &str,
    require_force_busy: bool,
    now_secs: u64,
) -> Result<Option<TerminalTeardownGrantMatch>, String> {
    let caller_root = canonical_path_buf(&validate_repo_root(caller_repo_path)?);
    let target_root = canonical_path_buf(Path::new(target_repo_path));

    let mut search_roots = vec![caller_root.clone()];
    if let Ok(common_dir) = crate::engine::git_cli::resolve_git_common_dir(&caller_root) {
        let common_canon = canonical_path_buf(&common_dir);
        if common_canon.file_name().and_then(|n| n.to_str()) == Some(".git") {
            if let Some(main_root) = common_canon.parent() {
                let main_canon = canonical_path_buf(main_root);
                if main_canon != caller_root {
                    search_roots.push(main_canon);
                }
            }
        }
    }

    for root in search_roots {
        let root_str = root.to_string_lossy().into_owned();
        let grants = list_active_grants_at(&root_str, now_secs)?;
        for grant in grants {
            let Some(ref td) = grant.terminal_teardown else {
                continue;
            };
            if require_force_busy && !td.allow_force_busy {
                continue;
            }
            let grant_root = canonical_path_buf(Path::new(&grant.repo_path));
            let scope_matches = match td.scope {
                TerminalTeardownScope::WorktreeOnly => {
                    grant_root == caller_root && target_root == caller_root
                }
                TerminalTeardownScope::RepoFamily => {
                    same_git_repo_family(&grant_root, &caller_root)
                        && same_git_repo_family(&caller_root, &target_root)
                }
            };
            if scope_matches {
                return Ok(Some(TerminalTeardownGrantMatch {
                    grant_id: grant.id,
                    granted_by: grant.granted_by,
                    reason: grant.reason,
                    scope: td.scope,
                    allow_force_busy: td.allow_force_busy,
                    expires_at_epoch_secs: grant.expires_at_epoch_secs,
                    expires_at: grant.expires_at,
                }));
            }
        }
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
                terminal_teardown: None,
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
                    terminal_teardown: None,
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
                terminal_teardown: None,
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
                terminal_teardown: None,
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
                terminal_teardown: None,
            },
            1_700_000_000,
        );
        assert!(err.is_err());
    }

    #[test]
    fn terminal_teardown_grant_worktree_vs_repo_family_force_busy_expiry_and_revoke() {
        let base = tempfile::tempdir().expect("tempdir");
        let main_dir = base.path().join("main");
        let sibling_dir = base.path().join("sibling");
        std::fs::create_dir_all(&main_dir).unwrap();

        let run_git = |cwd: &Path, args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .status_locked()
                .expect("git");
            assert!(status.success(), "git {args:?} failed");
        };
        run_git(&main_dir, &["init", "--quiet"]);
        run_git(&main_dir, &["config", "user.email", "test@example.com"]);
        run_git(&main_dir, &["config", "user.name", "Test"]);
        std::fs::write(main_dir.join("README.md"), "hi\n").unwrap();
        run_git(&main_dir, &["add", "README.md"]);
        run_git(&main_dir, &["commit", "--quiet", "-m", "init"]);
        run_git(
            &main_dir,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "sib",
                sibling_dir.to_str().unwrap(),
            ],
        );

        let main_str = main_dir.canonicalize().unwrap();
        let main_str = main_str.to_str().unwrap();
        let sib_str = sibling_dir.canonicalize().unwrap();
        let sib_str = sib_str.to_str().unwrap();

        // Backwards-compatible deserialization of legacy JSON without terminal_teardown.
        let legacy_json = serde_json::json!([{
            "id": "cap-legacy-1",
            "repo_path": main_str,
            "granted_by": "alice",
            "reason": "legacy",
            "path_globs": ["src/**"],
            "argv_prefixes": ["cargo test"],
            "created_at_epoch_secs": 1_700_000_000u64,
            "expires_at_epoch_secs": 1_700_000_600u64,
            "created_at": "2023-11-14T22:13:20Z",
            "expires_at": "2023-11-14T22:23:20Z",
            "ttl_secs": 600u64
        }]);
        let parsed: Vec<CapabilityGrant> = serde_json::from_value(legacy_json).expect("legacy");
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].terminal_teardown.is_none());

        // Create worktree_only grant without allow_force_busy.
        let wt_grant = create_grant_at(
            main_str,
            CreateGrantRequest {
                ttl_secs: 60,
                path_globs: vec![],
                argv_prefixes: vec![],
                reason: "sweep idle workers".into(),
                granted_by: Some("operator".into()),
                terminal_teardown: Some(TerminalTeardownGrant {
                    scope: TerminalTeardownScope::WorktreeOnly,
                    allow_force_busy: false,
                }),
            },
            1_700_000_000,
        )
        .expect("create worktree_only grant");

        // Teardown-only grant MUST NOT authorize shell commands in check_grant_match.
        assert!(
            check_grant_match_at(main_str, "rm -rf src", None, 1_700_000_010)
                .unwrap()
                .is_none()
        );

        // Matches same worktree when require_force_busy=false.
        let matched = check_terminal_teardown_grant_at(main_str, main_str, false, 1_700_000_010)
            .unwrap()
            .expect("worktree_only matches main");
        assert_eq!(matched.grant_id, wt_grant.id);
        assert!(!matched.allow_force_busy);

        // Refuses force_busy when allow_force_busy=false.
        assert!(
            check_terminal_teardown_grant_at(main_str, main_str, true, 1_700_000_010)
                .unwrap()
                .is_none()
        );

        // Refuses sibling worktree under worktree_only scope.
        assert!(
            check_terminal_teardown_grant_at(main_str, sib_str, false, 1_700_000_010)
                .unwrap()
                .is_none()
        );
        assert!(
            check_terminal_teardown_grant_at(sib_str, sib_str, false, 1_700_000_010)
                .unwrap()
                .is_none()
        );

        // Expired at t = created + 60.
        assert!(
            check_terminal_teardown_grant_at(main_str, main_str, false, 1_700_000_060)
                .unwrap()
                .is_none()
        );

        // Revoked grant immediately stops matching.
        assert!(revoke_grant(main_str, &wt_grant.id).unwrap());
        assert!(
            check_terminal_teardown_grant_at(main_str, main_str, false, 1_700_000_010)
                .unwrap()
                .is_none()
        );

        // RepoFamily grant with allow_force_busy=true covers sibling worktrees.
        let fam_grant = create_grant_at(
            main_str,
            CreateGrantRequest {
                ttl_secs: 120,
                path_globs: vec![],
                argv_prefixes: vec![],
                reason: "fleet cleanup".into(),
                granted_by: Some("operator".into()),
                terminal_teardown: Some(TerminalTeardownGrant {
                    scope: TerminalTeardownScope::RepoFamily,
                    allow_force_busy: true,
                }),
            },
            1_700_000_000,
        )
        .expect("create repo_family grant");

        let fam_match = check_terminal_teardown_grant_at(main_str, sib_str, true, 1_700_000_010)
            .unwrap()
            .expect("repo_family matches sibling");
        assert_eq!(fam_match.grant_id, fam_grant.id);
        assert!(fam_match.allow_force_busy);
        assert!(
            check_terminal_teardown_grant_at(sib_str, main_str, true, 1_700_000_010)
                .unwrap()
                .is_some()
        );
    }
}
