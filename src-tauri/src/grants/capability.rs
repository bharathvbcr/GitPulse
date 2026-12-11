//! Local persistent scoped capability grants (`TTL + path-glob + argv-prefix`).
//!
//! Stored in a host-owned user state directory (`0700` dir, `0600` files) keyed
//! by canonical repository path SHA-256 hash — never inside repository-tracked
//! or repository-local files such as `<repo>/.waylode/capability-grants.json`.
//! Enforces automatic TTL expiration, symlink-safe atomic persistence,
//! re-validation on load, shell-operator fail-closed argv prefix matching, and
//! strict exclusion of security-protected paths so a wildcard `*` grant can
//! never bypass `.git`, `.claude`, `.waylode`, `.gitpulse`, `.devcouncil`, or
//! `.mcp.json`.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_TTL_SECS: u64 = 7 * 86_400;
const MAX_SYMLINK_HOPS: usize = 40;
const CAPABILITY_GRANTS_DIR_ENV: &str = "WAYLODE_CAPABILITY_GRANTS_DIR";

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

/// Resolves the host-owned user state directory for capability grants.
fn host_grants_store_dir() -> Option<PathBuf> {
    if let Some(override_dir) =
        crate::env_compat::absolute_base(std::env::var_os(CAPABILITY_GRANTS_DIR_ENV))
    {
        return Some(override_dir);
    }
    #[cfg(target_os = "macos")]
    {
        crate::env_compat::absolute_base(std::env::var_os("HOME")).map(|home| {
            home.join("Library")
                .join("Application Support")
                .join("Waylode")
                .join("capability-grants")
        })
    }
    #[cfg(target_os = "windows")]
    {
        crate::env_compat::absolute_base(std::env::var_os("LOCALAPPDATA"))
            .map(|base| base.join("Waylode").join("capability-grants"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        crate::env_compat::xdg_base(
            std::env::var_os("XDG_STATE_HOME"),
            std::env::var_os("HOME"),
            ".local/state",
        )
        .map(|base| base.join("waylode").join("capability-grants"))
    }
}

fn repo_path_hash_hex(repo_root: &Path) -> String {
    let canonical = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf());
    let mut hasher = Sha256::new();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        hasher.update(canonical.as_os_str().as_bytes());
    }
    #[cfg(not(unix))]
    {
        hasher.update(canonical.to_string_lossy().as_bytes());
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn checked_grants_location(repo_root: &Path) -> Result<(PathBuf, PathBuf), String> {
    let store_dir = host_grants_store_dir().ok_or_else(|| {
        "unable to determine host user state directory for capability grants".to_string()
    })?;
    let file_path = store_dir.join(format!("{}.json", repo_path_hash_hex(repo_root)));
    Ok((store_dir, file_path))
}

/// Location of Waylode's capability grants file in host-owned user storage.
pub fn capability_grants_path(repo_root: &Path) -> PathBuf {
    let store_dir = host_grants_store_dir()
        .unwrap_or_else(|| crate::hooks::advisory_once::per_user_temp_dir("waylode-cap-grants"));
    store_dir.join(format!("{}.json", repo_path_hash_hex(repo_root)))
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

fn validate_persisted_grant(grant: &CapabilityGrant) -> Result<(), String> {
    if grant.id.trim().is_empty() {
        return Err("persisted capability grant has empty id".into());
    }
    if grant.ttl_secs == 0 || grant.ttl_secs > MAX_TTL_SECS {
        return Err(format!(
            "persisted capability grant {} has invalid ttl_secs {}",
            grant.id, grant.ttl_secs
        ));
    }
    if grant.expires_at_epoch_secs < grant.created_at_epoch_secs
        || grant
            .expires_at_epoch_secs
            .saturating_sub(grant.created_at_epoch_secs)
            > MAX_TTL_SECS
    {
        return Err(format!(
            "persisted capability grant {} exceeds MAX_TTL_SECS",
            grant.id
        ));
    }
    for glob in &grant.path_globs {
        validate_path_glob(glob).map_err(|e| {
            format!(
                "persisted capability grant {} has invalid path_glob: {e}",
                grant.id
            )
        })?;
    }
    for prefix in &grant.argv_prefixes {
        let trimmed = prefix.trim();
        if trimmed.is_empty() || tokenize_simple_command(trimmed).is_none() {
            return Err(format!(
                "persisted capability grant {} has invalid argv_prefix {prefix:?}",
                grant.id
            ));
        }
    }
    if grant.path_globs.is_empty() && grant.argv_prefixes.is_empty() {
        return Err(format!(
            "persisted capability grant {} has neither path_globs nor argv_prefixes",
            grant.id
        ));
    }
    Ok(())
}

fn read_grants_raw(repo_root: &Path) -> Result<Vec<CapabilityGrant>, String> {
    let (store_dir, path) = checked_grants_location(repo_root)?;
    match crate::ledger::read_checked_state_file(&path, Some(&store_dir)) {
        Ok(None) => Ok(Vec::new()),
        Ok(Some(raw)) => {
            if raw.trim().is_empty() {
                return Ok(Vec::new());
            }
            let grants = serde_json::from_str::<Vec<CapabilityGrant>>(&raw)
                .map_err(|e| format!("capability grants file is unreadable: {e}"))?;
            for grant in &grants {
                validate_persisted_grant(grant)?;
            }
            Ok(grants)
        }
        Err(e) => Err(e.to_string()),
    }
}

fn write_grants_atomic(repo_root: &Path, grants: &[CapabilityGrant]) -> Result<(), String> {
    let (dir, path) = checked_grants_location(repo_root)?;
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
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("failed to set permissions on {}: {e}", dir.display()))?;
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

#[derive(Debug, Clone)]
enum TailComponent {
    Normal(OsString),
    ParentDir,
}

fn path_normal_components(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

fn pop_last_component(path: &Path) -> Option<(PathBuf, Option<TailComponent>)> {
    let mut comps: Vec<Component<'_>> = path.components().collect();
    let last = comps.pop()?;
    let tail = match last {
        Component::Normal(seg) => Some(TailComponent::Normal(seg.to_os_string())),
        Component::ParentDir => Some(TailComponent::ParentDir),
        Component::CurDir => None,
        Component::RootDir | Component::Prefix(_) => return None,
    };
    if comps.is_empty() {
        return None;
    }
    let mut prefix = PathBuf::new();
    for c in comps {
        prefix.push(c.as_os_str());
    }
    Some((prefix, tail))
}

fn canonicalize_deepest_existing(path: &Path) -> Option<PathBuf> {
    let mut current = path.to_path_buf();
    let mut tail: Vec<TailComponent> = Vec::new();
    let mut symlink_hops = 0usize;

    loop {
        if let Ok(mut resolved) = current.canonicalize() {
            for comp in tail.into_iter().rev() {
                match comp {
                    TailComponent::Normal(seg) => resolved.push(seg),
                    TailComponent::ParentDir => {
                        if !resolved.pop() {
                            return None;
                        }
                    }
                }
            }
            return Some(resolved);
        }

        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                symlink_hops += 1;
                if symlink_hops > MAX_SYMLINK_HOPS {
                    return None;
                }
                let target = std::fs::read_link(&current).ok()?;
                let mut next = if target.is_absolute() {
                    target
                } else {
                    let (parent, _) = pop_last_component(&current)?;
                    parent.join(target)
                };
                for comp in tail.drain(..).rev() {
                    match comp {
                        TailComponent::Normal(seg) => next.push(seg),
                        TailComponent::ParentDir => next.push(".."),
                    }
                }
                current = next;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let (prefix, popped) = pop_last_component(&current)?;
                if let Some(comp) = popped {
                    tail.push(comp);
                }
                current = prefix;
            }
            _ => return None,
        }
    }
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
    if repo_relative && parts.iter().any(|p| p.eq_ignore_ascii_case(".mcp.json")) {
        return true;
    }
    for win in parts.windows(2) {
        if win[0].eq_ignore_ascii_case("Library") && win[1].eq_ignore_ascii_case("Keychains") {
            return true;
        }
    }
    false
}

/// Returns true when `candidate` (interpreted relative to `base_dir` if
/// relative) names a protected configuration, hook, grant-ledger, or
/// credential path that no capability grant may cover.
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

    let canon_root = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf());
    let canon_base =
        canonicalize_deepest_existing(base_dir).unwrap_or_else(|| base_dir.to_path_buf());
    let path = Path::new(&normalized);

    if !path.is_absolute() {
        if canon_base == canon_root {
            let Some(parts) = clean_relative_components(&normalized) else {
                // Escapes repo root via `..`: treat as non-grantable/protected.
                return true;
            };
            if components_are_protected(&parts, true) {
                return true;
            }
        }
        let joined = canon_base.join(&normalized);
        let Some(resolved) = canonicalize_deepest_existing(&joined) else {
            return true;
        };
        if let Ok(rel) = resolved.strip_prefix(&canon_root) {
            let rel_parts = path_normal_components(rel);
            return components_are_protected(&rel_parts, true);
        }
        // Relative path resolved outside repository root (e.g. via `..` or symlink).
        return true;
    }

    let lexically_in_repo = path
        .strip_prefix(repo_root)
        .ok()
        .or_else(|| path.strip_prefix(&canon_root).ok());
    if let Some(rel) = lexically_in_repo {
        let rel_parts = path_normal_components(rel);
        if components_are_protected(&rel_parts, true) {
            return true;
        }
    }
    let abs_parts = path_normal_components(path);
    if components_are_protected(&abs_parts, false) {
        return true;
    }

    let Some(resolved) = canonicalize_deepest_existing(path) else {
        return true;
    };
    if let Ok(rel) = resolved.strip_prefix(&canon_root) {
        let rel_parts = path_normal_components(rel);
        return components_are_protected(&rel_parts, true);
    }
    if lexically_in_repo.is_some() {
        // Lexically inside repo_root, but symlink resolution escaped repo_root.
        return true;
    }
    let resolved_abs_parts = path_normal_components(&resolved);
    components_are_protected(&resolved_abs_parts, false)
}

/// Returns true when `candidate` names a protected configuration, hook,
/// grant-ledger, or credential path that no capability grant may cover.
pub fn is_protected_path(repo_root: &Path, candidate: &str) -> bool {
    is_protected_path_in(repo_root, repo_root, candidate)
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
    if normalized_globs.is_empty() && normalized_prefixes.is_empty() {
        return Err("capability grant must specify at least one path_glob or argv_prefix".into());
    }

    let repo_root = validate_repo_root(repo_path)?;
    let repo_waylode = repo_root.join(".waylode");
    if let Ok(meta) = std::fs::symlink_metadata(&repo_waylode) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to create capability grant for repository with symlinked {}",
                repo_waylode.display()
            ));
        }
    }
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
    canon_root: &Path,
    working_dir: Option<&str>,
) -> Result<(PathBuf, Option<String>), String> {
    let Some(raw) = working_dir.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((canon_root.to_path_buf(), None));
    };
    if raw.contains('\0') || raw == "~" || raw.starts_with("~/") {
        return Err(format!("working_dir `{raw}` is outside repository root"));
    }
    if is_protected_path_in(canon_root, canon_root, raw) {
        return Err(format!("working_dir `{raw}` is protected"));
    }
    let p = Path::new(raw);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        canon_root.join(p)
    };
    let resolved = canonicalize_deepest_existing(&abs)
        .ok_or_else(|| format!("working_dir `{raw}` could not be resolved"))?;
    let rel = resolved
        .strip_prefix(canon_root)
        .map_err(|_| format!("working_dir `{raw}` is outside repository root"))?;
    let rel_parts = path_normal_components(rel);
    if components_are_protected(&rel_parts, true) {
        return Err(format!("working_dir `{raw}` resolves to a protected path"));
    }
    if rel_parts.is_empty() {
        Ok((canon_root.to_path_buf(), None))
    } else {
        Ok((resolved, Some(rel_parts.join("/"))))
    }
}

fn extract_short_flag_candidates(
    tok: &str,
    canon_root: &Path,
    effective_dir: &Path,
    out: &mut Vec<String>,
) {
    let Some(body) = tok.strip_prefix('-') else {
        return;
    };
    if body.is_empty() || body.starts_with('-') {
        return;
    }
    if !body.contains('/') && !body.contains('\\') && !body.contains('.') {
        return;
    }

    // Check every suffix after leading ASCII alphanumeric flag character(s)
    // that contains `/`, `\`, or `.`. Fail closed by emitting any suffix that
    // resolves to a protected path or escapes the repository.
    let mut emitted_unsafe = false;
    let mut first_attached: Option<String> = None;
    for (idx, ch) in body.char_indices() {
        if idx > 0 {
            let suffix = &body[idx..];
            if suffix.contains('/') || suffix.contains('\\') || suffix.contains('.') {
                let norm = normalize_slash_path(suffix);
                if !norm.is_empty() {
                    if idx == 1 {
                        first_attached = Some(norm.clone());
                    }
                    if is_protected_path_in(canon_root, effective_dir, &norm)
                        || to_repo_relative_in(canon_root, effective_dir, &norm).is_none()
                    {
                        out.push(norm);
                        emitted_unsafe = true;
                        break;
                    }
                }
            }
        }
        if !ch.is_ascii_alphanumeric() {
            break;
        }
    }

    if !emitted_unsafe {
        if let Some(norm) = first_attached {
            if norm.contains('/')
                || norm.starts_with('.')
                || effective_dir.join(&norm).symlink_metadata().is_ok()
            {
                out.push(norm);
            }
        }
    }
}

fn extract_path_candidates(
    tokens: &[String],
    canon_root: &Path,
    effective_dir: &Path,
) -> Vec<String> {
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
            extract_short_flag_candidates(tok, canon_root, effective_dir, &mut out);
            continue;
        } else {
            tok.as_str()
        };
        let norm = normalize_slash_path(candidate);
        if norm.is_empty() {
            continue;
        }
        if is_protected_path_in(canon_root, effective_dir, &norm)
            || norm.contains('/')
            || norm.starts_with('.')
            || effective_dir.join(&norm).symlink_metadata().is_ok()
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
    let canon_root = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf());
    let canon_base =
        canonicalize_deepest_existing(base_dir).unwrap_or_else(|| base_dir.to_path_buf());
    let p = Path::new(&norm);
    let full = if p.is_absolute() {
        p.to_path_buf()
    } else {
        canon_base.join(p)
    };
    let resolved = canonicalize_deepest_existing(&full)?;
    let rel = resolved.strip_prefix(&canon_root).ok()?;
    let rel_parts = path_normal_components(rel);
    if components_are_protected(&rel_parts, true) {
        return None;
    }
    Some(rel_parts.join("/"))
}

#[cfg(test)]
fn to_repo_relative(repo_root: &Path, candidate: &str) -> Option<String> {
    to_repo_relative_in(repo_root, repo_root, candidate)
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
    let canon_root = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.clone());

    let (effective_dir, wd_rel) = match resolve_working_dir(&canon_root, working_dir) {
        Ok(pair) => pair,
        Err(_) => return Ok(None),
    };

    let path_candidates = extract_path_candidates(&cmd_tokens, &canon_root, &effective_dir);
    for cand in &path_candidates {
        if is_protected_path_in(&canon_root, &effective_dir, cand) {
            return Ok(None);
        }
    }

    let mut targets: Vec<String> = Vec::new();
    for cand in &path_candidates {
        let Some(rel) = to_repo_relative_in(&canon_root, &effective_dir, cand) else {
            return Ok(None);
        };
        if rel.is_empty() {
            targets.push(".".to_string());
        } else {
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
    fn symlinks_short_flags_protected_wd_and_forged_repo_ledger_are_blocked() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let repo_a = temp_repo();
        let repo_a_str = repo_a.path().to_str().unwrap().to_string();
        std::fs::create_dir_all(repo_a.path().join("src")).unwrap();
        std::fs::create_dir_all(repo_a.path().join(".git/hooks")).unwrap();
        symlink("../.git/hooks", repo_a.path().join("src/link")).unwrap();
        // Also plant a dangling symlink to a non-existent hook file.
        symlink(
            "../.git/hooks/pre-commit-dangling",
            repo_a.path().join("src/dangling"),
        )
        .unwrap();

        let g = create_grant(
            &repo_a_str,
            CreateGrantRequest {
                ttl_secs: 300,
                path_globs: vec!["src/**".into()],
                argv_prefixes: vec!["touch".into(), "cp".into()],
                reason: "narrow src grant".into(),
                granted_by: Some("dev".into()),
            },
        )
        .expect("create narrow grant");

        // Verify ledger lives in host storage (not inside repo_a) with 0700/0600 permissions.
        let store_path = capability_grants_path(repo_a.path());
        assert!(!store_path.starts_with(repo_a.path()));
        assert!(!repo_a
            .path()
            .join(".waylode/capability-grants.json")
            .exists());
        let dir_mode = std::fs::metadata(store_path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = std::fs::metadata(&store_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "host grants dir must be mode 0700");
        assert_eq!(file_mode, 0o600, "host grants file must be mode 0600");

        // Legitimate file operations under src/ still match.
        assert!(check_grant_match(&repo_a_str, "touch src/marker.txt", None)
            .unwrap()
            .is_some());
        assert!(
            check_grant_match(&repo_a_str, "cp -t src/out src/marker.txt", None)
                .unwrap()
                .is_some()
        );
        assert!(check_grant_match(
            &repo_a_str,
            "cp --target-directory=src/out src/marker.txt",
            None
        )
        .unwrap()
        .is_some());

        // Verification cases 1-3: symlinks (relative & absolute) and attached short flags.
        assert!(
            check_grant_match(&repo_a_str, "touch src/link/pre-commit-marker", None)
                .unwrap()
                .is_none(),
            "relative symlink into .git/hooks must be blocked"
        );
        assert!(
            check_grant_match(
                &repo_a_str,
                &format!("touch {repo_a_str}/src/link/pre-commit-marker"),
                None
            )
            .unwrap()
            .is_none(),
            "absolute symlink into .git/hooks must be blocked"
        );
        assert!(
            check_grant_match(&repo_a_str, "touch src/dangling", None)
                .unwrap()
                .is_none(),
            "dangling symlink into .git/hooks must be blocked"
        );
        assert!(
            check_grant_match(&repo_a_str, "cp -t.git/hooks src/marker.txt", None)
                .unwrap()
                .is_none(),
            "attached short flag -t.git/hooks must be blocked"
        );
        assert!(
            check_grant_match(
                &repo_a_str,
                "cp -o.git/hooks/pre-commit src/marker.txt",
                None
            )
            .unwrap()
            .is_none(),
            "attached short flag -o.git/hooks/pre-commit must be blocked"
        );
        assert!(
            check_grant_match(&repo_a_str, "cp -rt.git/hooks src/marker.txt", None)
                .unwrap()
                .is_none(),
            "combined short flag -rt.git/hooks must be blocked"
        );
        assert!(
            check_grant_match(&repo_a_str, "cp -f/etc/passwd src/marker.txt", None)
                .unwrap()
                .is_none(),
            "out-of-repo attached short flag must be blocked"
        );
        // Relative operand resolved against working_dir = "src" must catch symlink & parent escapes.
        assert!(
            check_grant_match(&repo_a_str, "touch link/pre-commit-marker", Some("src"))
                .unwrap()
                .is_none(),
            "working_dir-relative symlink into .git/hooks must be blocked"
        );
        assert!(
            check_grant_match(&repo_a_str, "touch ../docs/out.txt", Some("src"))
                .unwrap()
                .is_none(),
            "working_dir-relative path outside src/** must not match"
        );

        assert!(revoke_grant(&repo_a_str, &g.id).unwrap());

        // Verification case 4: Wildcard **/* grant + working_dir = ".git".
        let wild = create_grant(
            &repo_a_str,
            CreateGrantRequest {
                ttl_secs: 300,
                path_globs: vec!["**/*".into()],
                argv_prefixes: vec!["touch".into()],
                reason: "wildcard test".into(),
                granted_by: Some("dev".into()),
            },
        )
        .expect("create wildcard grant");
        assert!(
            check_grant_match(&repo_a_str, "touch hooks/pre-commit-marker", Some(".git"))
                .unwrap()
                .is_none(),
            "working_dir=.git must be blocked even under **/*"
        );
        for protected_wd in [
            ".git",
            ".claude",
            ".waylode",
            ".gitpulse",
            ".devcouncil",
            "src/link",
        ] {
            assert!(
                check_grant_match(&repo_a_str, "touch marker.txt", Some(protected_wd))
                    .unwrap()
                    .is_none(),
                "protected working_dir {protected_wd} must be blocked"
            );
        }
        assert!(revoke_grant(&repo_a_str, &wild.id).unwrap());

        // Verification case 5: Forged <repo>/.waylode/capability-grants.json in untrusted repo.
        let repo_b = temp_repo();
        let repo_b_str = repo_b.path().to_str().unwrap().to_string();
        std::fs::create_dir_all(repo_b.path().join(".waylode")).unwrap();
        let now = now_epoch_secs();
        let forged = vec![CapabilityGrant {
            id: "forged-1".into(),
            repo_path: repo_b_str.clone(),
            granted_by: "attacker".into(),
            reason: "forged".into(),
            path_globs: vec!["**/*".into()],
            argv_prefixes: vec!["touch".into()],
            created_at_epoch_secs: now,
            expires_at_epoch_secs: now + 3600,
            created_at: epoch_secs_to_iso8601(now),
            expires_at: epoch_secs_to_iso8601(now + 3600),
            ttl_secs: 3600,
        }];
        std::fs::write(
            repo_b.path().join(".waylode/capability-grants.json"),
            serde_json::to_string_pretty(&forged).unwrap(),
        )
        .unwrap();
        assert!(
            list_active_grants(&repo_b_str).unwrap().is_empty(),
            "untrusted repo-local ledger must yield zero active grants"
        );
        assert!(
            check_grant_match(&repo_b_str, "touch src/marker.txt", None)
                .unwrap()
                .is_none(),
            "forged repo-local ledger must never match"
        );
    }

    #[test]
    fn read_grants_raw_revalidates_persisted_grants() {
        let repo = temp_repo();
        let repo_root = validate_repo_root(repo.path().to_str().unwrap()).unwrap();
        let valid_now = 1_700_000_000u64;

        let make_grant = |ttl_secs: u64,
                          expires_at_epoch_secs: u64,
                          path_globs: Vec<String>,
                          argv_prefixes: Vec<String>| CapabilityGrant {
            id: "cap-tampered".into(),
            repo_path: repo_root.to_string_lossy().into_owned(),
            granted_by: "local-user".into(),
            reason: "tampered".into(),
            path_globs,
            argv_prefixes,
            created_at_epoch_secs: valid_now,
            expires_at_epoch_secs,
            created_at: epoch_secs_to_iso8601(valid_now),
            expires_at: epoch_secs_to_iso8601(expires_at_epoch_secs),
            ttl_secs,
        };

        let invalid_cases = [
            make_grant(
                MAX_TTL_SECS + 1,
                valid_now + MAX_TTL_SECS + 1,
                vec!["src/**".into()],
                vec![],
            ),
            make_grant(
                60,
                valid_now + MAX_TTL_SECS + 10,
                vec!["src/**".into()],
                vec![],
            ),
            make_grant(60, valid_now + 60, vec![".git/**".into()], vec![]),
            make_grant(60, valid_now + 60, vec![".devcouncil/**".into()], vec![]),
            make_grant(
                60,
                valid_now + 60,
                vec![],
                vec!["touch src/a && rm -rf /".into()],
            ),
            make_grant(60, valid_now + 60, vec![], vec![]),
        ];

        for bad in invalid_cases {
            write_grants_atomic(&repo_root, &[bad]).unwrap();
            assert!(
                read_grants_raw(&repo_root).is_err(),
                "tampered persisted grant must be rejected on read"
            );
        }

        // Clean up the test host ledger file.
        let _ = std::fs::remove_file(capability_grants_path(&repo_root));
    }

    #[test]
    fn to_repo_relative_canonicalizes_nonexistent_leaf_under_symlink() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let repo = temp_repo();
            std::fs::create_dir_all(repo.path().join("src")).unwrap();
            std::fs::create_dir_all(repo.path().join(".git/hooks")).unwrap();
            symlink("../.git/hooks", repo.path().join("src/link")).unwrap();

            assert!(to_repo_relative(repo.path(), "src/link/pre-commit-marker").is_none());
            assert!(to_repo_relative(
                repo.path(),
                &format!("{}/src/link/pre-commit-marker", repo.path().display())
            )
            .is_none());
            assert_eq!(
                to_repo_relative(repo.path(), "src/new_dir/file.rs").as_deref(),
                Some("src/new_dir/file.rs")
            );
        }
    }
}
