// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

/// Whether a grant read back from the ledger is one [`create_grant_at`] could have written.
///
/// The ledger is a file in the repository, so an entry may have been edited by hand or have
/// arrived with a clone. One that outlives the longest lifetime, names a protected or outside
/// place, or carries a shell operator was never offered to a person in that form.
fn persisted_grant_is_valid(grant: &CapabilityGrant) -> bool {
    !grant.id.trim().is_empty()
        && (1..=MAX_TTL_SECS).contains(&grant.ttl_secs)
        && grant
            .expires_at_epoch_secs
            .checked_sub(grant.created_at_epoch_secs)
            .is_some_and(|life| life <= MAX_TTL_SECS)
        && !(grant.path_globs.is_empty() && grant.argv_prefixes.is_empty())
        && grant
            .path_globs
            .iter()
            .all(|glob| validate_path_glob(glob).is_ok())
        && grant.argv_prefixes.iter().all(|prefix| {
            let trimmed = prefix.trim();
            !trimmed.is_empty() && tokenize_simple_command(trimmed).is_some()
        })
}

/// The grants in the ledger that [`persisted_grant_is_valid`] accepts. The others are left
/// out rather than reported, so they cover nothing, are not listed, and go at the next write,
/// while the grants a person did make keep working and can still be revoked.
fn read_grants_raw(repo_root: &Path) -> Result<Vec<CapabilityGrant>, String> {
    let path = capability_grants_path(repo_root);
    match crate::ledger::read_checked_state_file(&path, Some(repo_root)) {
        Ok(None) => Ok(Vec::new()),
        Ok(Some(raw)) => {
            if raw.trim().is_empty() {
                return Ok(Vec::new());
            }
            let mut grants = serde_json::from_str::<Vec<CapabilityGrant>>(&raw)
                .map_err(|e| format!("capability grants file is unreadable: {e}"))?;
            grants.retain(persisted_grant_is_valid);
            Ok(grants)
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
    // What Waylode keeps in the Git folder and decides by, which the harness protects as well.
    let is = |part: &String, names: &[&str]| names.iter().any(|n| part.eq_ignore_ascii_case(n));
    let own_state = match parts {
        [.., own, lanes, file] if is(own, &["gitpulse"]) && is(lanes, &["lanes"]) => {
            is(file, &["handoffs.json", "peers.json", "statements.json"])
        }
        [.., own, file] if is(own, &["gitpulse"]) => is(file, &["trace.key", "campaign.key"]),
        _ => false,
    };
    if own_state {
        return true;
    }
    if repo_relative && parts.len() == 1 && parts[0].eq_ignore_ascii_case(".mcp.json") {
        return true;
    }
    if repo_relative && parts.iter().any(|part| part.eq_ignore_ascii_case(".codex")) {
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

fn canonical_repo_root(repo_root: &Path) -> PathBuf {
    repo_root
        .canonicalize()
        .unwrap_or_else(|_| crate::harness::resolve_existing_prefix_and_tail(repo_root))
}

fn path_normal_components(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

/// Returns true when `candidate` names a protected configuration, hook,
/// grant-ledger, or credential path that no capability grant may cover, or
/// when symlink resolution escapes `repo_root` or fails closed.
pub fn is_protected_path(repo_root: &Path, candidate: &str) -> bool {
    let normalized = normalize_slash_path(candidate);
    if normalized.is_empty() {
        return false;
    }
    if normalized.contains('\0') {
        return true;
    }
    let canon_repo = canonical_repo_root(repo_root);

    if normalized.starts_with("~/") || normalized == "~" {
        let trimmed = normalized.strip_prefix("~/").unwrap_or("");
        let parts: Vec<String> = trimmed
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if components_are_protected(&parts, false) {
            return true;
        }
        let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
        else {
            return true;
        };
        let expanded = if trimmed.is_empty() {
            PathBuf::from(home)
        } else {
            PathBuf::from(home).join(trimmed)
        };
        let Some(resolved) = crate::harness::resolve_existing_prefix_and_tail_checked(&expanded)
        else {
            return true;
        };
        let Ok(rel) = resolved.strip_prefix(&canon_repo) else {
            return true;
        };
        let rel_parts = path_normal_components(rel);
        return components_are_protected(&rel_parts, true);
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
        let joined = canon_repo.join(&normalized);
        let Some(resolved) = crate::harness::resolve_existing_prefix_and_tail_checked(&joined)
        else {
            return true;
        };
        let Ok(rel) = resolved.strip_prefix(&canon_repo) else {
            return true;
        };
        let rel_parts = path_normal_components(rel);
        return components_are_protected(&rel_parts, true);
    }

    if let Ok(rel) = path
        .strip_prefix(&canon_repo)
        .or_else(|_| path.strip_prefix(repo_root))
    {
        let rel_parts = path_normal_components(rel);
        if components_are_protected(&rel_parts, true) {
            return true;
        }
    }
    let abs_parts = path_normal_components(path);
    if components_are_protected(&abs_parts, false) {
        return true;
    }

    let Some(resolved) = crate::harness::resolve_existing_prefix_and_tail_checked(path) else {
        return true;
    };
    let Ok(rel) = resolved.strip_prefix(&canon_repo) else {
        return true;
    };
    let rel_parts = path_normal_components(rel);
    components_are_protected(&rel_parts, true)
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
/// shell chaining, pipelines, subshell expansions, newlines, or redirections, or an unquoted
/// brace or glob: what those become is decided by the shell, after this looked.
/// Programs that write only to the paths they are given, or write nothing. Any other may
/// write where it runs (an archive tool, a build), or do what a file tells it.
const WRITES_ONLY_ITS_ARGUMENTS: &[&str] = &[
    "cat", "chmod", "cmp", "cp", "diff", "grep", "head", "ls", "mkdir", "mv", "rm", "rmdir",
    "stat", "tail", "tee", "touch", "wc",
];

/// Whether a path glob stands for the whole repository.
fn covers_repository(glob: &str) -> bool {
    matches!(glob, "*" | "**" | "**/*" | ".")
}

/// Whether some command starting with `prefix` can be held to folders: the programs
/// [`stays_inside`] accepts.
fn fits_folders(prefix: &str) -> bool {
    let tokens = tokenize_simple_command(prefix).unwrap_or_default();
    match tokens.first().map(String::as_str) {
        Some("git") => tokens.get(1).is_none_or(|sub| sub == "add"),
        Some(program) => WRITES_ONLY_ITS_ARGUMENTS.contains(&program),
        None => false,
    }
}

/// Whether a command that names only places inside `glob` can write nowhere else: its program
/// is known to keep to its arguments, and no file it makes under one of them is already a
/// link that leads out. Where the command runs says nothing: a shell or a build may write
/// anywhere.
fn stays_inside(repo_root: &Path, tokens: &[String], wd_rel: Option<&str>, glob: &str) -> bool {
    let program = tokens.first().map(String::as_str).unwrap_or_default();
    let operands: Vec<&String> = tokens
        .iter()
        .skip(1)
        .filter(|token| !token.starts_with('-'))
        .collect();
    if program == "git" {
        // It writes the index. Without a path it takes the whole repository, a path that
        // starts with `:` is not a path, and a list of paths in a file is not read here.
        let words = &operands[operands.len().min(1)..];
        return tokens.get(1).is_some_and(|sub| sub == "add")
            && !words.is_empty()
            && words.iter().all(|path| !path.starts_with(':'))
            && tokens.iter().all(|token| {
                !token.starts_with("--pathspec") && token != "--no-literal-pathspecs"
            });
    }
    if !WRITES_ONLY_ITS_ARGUMENTS.contains(&program) {
        return false;
    }
    if !matches!(program, "cp" | "mv") {
        return true;
    }
    // Into a folder, these write a name taken from the other operand.
    let place = |path: &str| match wd_rel {
        Some(wd) if !Path::new(path).is_absolute() => format!("{wd}/{path}"),
        _ => path.to_owned(),
    };
    let named: Vec<String> = tokens
        .iter()
        .skip(1)
        .filter_map(|token| match token.split_once('=') {
            Some((_, value)) if token.starts_with('-') => Some(place(value)),
            _ if token.starts_with('-') => None,
            _ => Some(place(token)),
        })
        .collect();
    // These copy folders over folders, or rebuild the source's path under the target.
    let deep = tokens.iter().any(|token| {
        matches!(token.as_str(), "--recursive" | "--archive" | "--parents")
            || (token.starts_with('-')
                && !token.starts_with("--")
                && token.contains(['r', 'R', 'a']))
    });
    // These copy what is in a folder, under names that are not on the command line.
    if deep
        && named
            .iter()
            .any(|path| path.ends_with('/') || path.ends_with("/.") || path == ".")
    {
        return false;
    }
    let folders = named.iter().filter(|path| repo_root.join(path).is_dir());
    folders.into_iter().all(|folder| {
        named.iter().filter(|path| *path != folder).all(|source| {
            let Some(name) = Path::new(source).file_name() else {
                return false;
            };
            let target = format!("{folder}/{}", name.to_string_lossy());
            let there = std::fs::symlink_metadata(repo_root.join(&target)).is_ok();
            if there && deep {
                return false;
            }
            to_repo_relative(repo_root, &target).is_some_and(|real| glob_match(glob, &real))
        })
    })
}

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
                    // In double quotes a backslash is itself before anything else.
                    if !matches!(next, '"' | '\\' | '$' | '`') {
                        current.push('\\');
                    }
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
                '$' | '{' | '}' | '*' | '?' | '[' | ']' | '(' | ')' => return None,
                '#' | '!' if !in_token => return None,
                // `~name` is someone's home folder, and the shell also expands `~` after an
                // `=` or a `:`. Only a leading `~` or `~/` is read here.
                '~' if (!in_token && !matches!(chars.peek(), None | Some(' ' | '\t' | '/')))
                    || (in_token && current.ends_with(['=', ':'])) =>
                {
                    return None
                }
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

    if !normalized_globs.is_empty() && !normalized_globs.iter().any(|g| covers_repository(g)) {
        if let Some(prefix) = normalized_prefixes.iter().find(|p| !fits_folders(p)) {
            return Err(format!(
                "a grant for {} cannot allow `{prefix}`: what that command writes is not on its command line, so it cannot be held to a folder and the grant would never apply. To allow it, create the grant without a path glob; it then holds for the whole repository",
                normalized_globs.join(", ")
            ));
        }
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
    // One dated in the future was not made on this clock; its lifetime would start late.
    Ok(grants
        .into_iter()
        .filter(|g| g.created_at_epoch_secs <= now_secs && g.expires_at_epoch_secs > now_secs)
        .collect())
}

fn resolve_working_dir_relative(
    repo_root: &Path,
    working_dir: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(raw) = working_dir.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let normalized = normalize_slash_path(raw);
    if normalized.is_empty() || normalized.contains('\0') {
        return Err(format!("working_dir `{raw}` is invalid"));
    }
    if normalized == "~" || normalized.starts_with("~/") {
        return Err(format!("working_dir `{raw}` is outside repository root"));
    }
    let canon_repo = canonical_repo_root(repo_root);
    let p = Path::new(&normalized);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        canon_repo.join(p)
    };
    let resolved = crate::harness::resolve_existing_prefix_and_tail_checked(&abs)
        .ok_or_else(|| format!("working_dir `{raw}` exceeded symlink resolution limit"))?;
    if resolved == canon_repo {
        return Ok(None);
    }
    let rel = resolved
        .strip_prefix(&canon_repo)
        .map_err(|_| format!("working_dir `{raw}` is outside repository root"))?;
    Ok(Some(normalize_slash_path(&rel.to_string_lossy())))
}

/// The paths a command names, each spelled from the repository root: a relative one is
/// relative to `wd_rel`, the directory the command runs in (`None` for the root).
fn extract_path_candidates(
    tokens: &[String],
    repo_root: &Path,
    wd_rel: Option<&str>,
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
            continue;
        } else {
            tok.as_str()
        };
        let norm = normalize_slash_path(candidate);
        if norm.is_empty() {
            continue;
        }
        let from_root = match wd_rel {
            Some(wd)
                if !Path::new(&norm).is_absolute() && norm != "~" && !norm.starts_with("~/") =>
            {
                format!("{wd}/{norm}")
            }
            _ => norm.clone(),
        };
        let joined = repo_root.join(&from_root);
        if is_protected_path(repo_root, &from_root)
            || norm.contains('/')
            || norm.starts_with('.')
            || joined.exists()
            || std::fs::symlink_metadata(&joined).is_ok()
        {
            out.push(from_root);
        }
    }
    out
}

/// Every place the words after a grant's own (`rest`) may name, spelled from the repository
/// root, or `None` when one of them could name a place this cannot read.
///
/// A word is an operand whether or not a file of that name exists, because a command may be
/// about to make it. `known` is how many leading words the grant names itself.
fn operands_after(tokens: &[String], known: usize, wd_rel: Option<&str>) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for token in tokens.iter().skip(known.max(1)) {
        let named: Vec<&str> = match token.split_once('=') {
            Some((_, value)) if token.starts_with('-') => vec![value],
            Some((_, value)) => vec![token, value],
            // `-tdocs` and `-t../docs` hold a value where `-rf` holds letters.
            None if token.starts_with('-') => {
                if token.starts_with("--") || token.len() <= 2 {
                    continue;
                }
                return None;
            }
            None => vec![token],
        };
        for name in named {
            let name = normalize_slash_path(name);
            if name.is_empty() {
                continue;
            }
            out.push(match wd_rel {
                Some(wd) if !Path::new(&name).is_absolute() && !name.starts_with('~') => {
                    format!("{wd}/{name}")
                }
                _ => name,
            });
        }
    }
    Some(out)
}

/// Whether a word after the grant's own holds a path this cannot read apart: a flag with a
/// value attached to it, or a variable set in front of the program.
fn hides_a_path(tokens: &[String], known: usize) -> bool {
    let assigns = known == 0
        && tokens.first().is_some_and(|first| {
            first.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
        });
    assigns
        || tokens.iter().skip(known.max(1)).any(|token| {
            token.starts_with('-')
                && !token.contains('=')
                && (token.contains(['/', '\\', '~']) || token.contains(".."))
        })
}

/// Whether a short flag carries, attached to it, a place no grant may cover: `-thooks` run in
/// `.git`, or `-tlink` where `link` leads out of the repository.
///
/// Which letters of such a word are flags is the program's to say, so every tail after a
/// leading letter is read as a possible value. A tail that names nothing protected, like the
/// `f` of `-rf` or the `5` of `-n5`, changes nothing. A word holding `=` is read the same
/// way, since `-te=x` may name a directory called `e=x`.
fn flag_value_is_protected(repo_root: &Path, tokens: &[String], wd_rel: Option<&str>) -> bool {
    tokens
        .iter()
        .skip(1)
        .filter(|token| token.starts_with('-') && !token.starts_with("--"))
        .any(|token| {
            let letters = token[1..]
                .bytes()
                .take_while(u8::is_ascii_alphabetic)
                .count();
            (1..=letters).any(|taken| {
                let value = normalize_slash_path(&token[1 + taken..]);
                if value.is_empty() {
                    return false;
                }
                let from_root = match wd_rel {
                    Some(wd) if !Path::new(&value).is_absolute() && !value.starts_with('~') => {
                        format!("{wd}/{value}")
                    }
                    _ => value,
                };
                is_protected_path(repo_root, &from_root)
            })
        })
}

fn to_repo_relative(repo_root: &Path, candidate: &str) -> Option<String> {
    let normalized = normalize_slash_path(candidate);
    if normalized.is_empty() || normalized.contains('\0') {
        return None;
    }
    if normalized == "~" || normalized.starts_with("~/") {
        return None;
    }
    let canon_repo = canonical_repo_root(repo_root);
    let p = Path::new(&normalized);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        clean_relative_components(&normalized)?;
        canon_repo.join(p)
    };
    let resolved = crate::harness::resolve_existing_prefix_and_tail_checked(&abs)?;
    let rel = resolved.strip_prefix(&canon_repo).ok()?;
    let rel_parts = path_normal_components(rel);
    Some(rel_parts.join("/"))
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
    let mut path_candidates = extract_path_candidates(&cmd_tokens, &repo_root, wd_rel.as_deref());
    let assigned: Vec<String> = cmd_tokens
        .iter()
        .filter(|token| !token.starts_with('-'))
        .filter_map(|token| token.split_once('=').map(|(_, value)| value.to_owned()))
        .collect();
    let program = vec![String::new()];
    path_candidates.extend(extract_path_candidates(
        &[program, assigned].concat(),
        &repo_root,
        wd_rel.as_deref(),
    ));
    for cand in &path_candidates {
        if is_protected_path(&repo_root, cand) {
            return Ok(None);
        }
    }
    if flag_value_is_protected(&repo_root, &cmd_tokens, wd_rel.as_deref()) {
        return Ok(None);
    }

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
        if let Some(rel) = wd_rel.as_ref() {
            if !rel.is_empty() {
                targets.push(rel.clone());
            }
        }
    }

    let grants = list_active_grants_at(repo_path, now_secs)?;
    for grant in grants {
        let mut known = 0usize;
        let matched_argv_prefix = if grant.argv_prefixes.is_empty() {
            None
        } else {
            let found = grant.argv_prefixes.iter().find(|prefix| {
                let Some(prefix_tokens) = tokenize_simple_command(prefix) else {
                    return false;
                };
                let matches = cmd_tokens.len() >= prefix_tokens.len()
                    && cmd_tokens[..prefix_tokens.len()] == prefix_tokens[..];
                if matches {
                    known = prefix_tokens.len();
                }
                matches
            });
            match found {
                Some(p) => Some(p.clone()),
                None => continue,
            }
        };

        if hides_a_path(&cmd_tokens, known) {
            continue;
        }
        let repo_wide = grant
            .path_globs
            .iter()
            .find(|g| covers_repository(g))
            .cloned();
        // A grant for some folders has to know every place the command names. One for the
        // whole repository only has to know that each is inside it, as checked above.
        let mut targets = targets.clone();
        if !grant.path_globs.is_empty() && repo_wide.is_none() {
            let Some(operands) = operands_after(&cmd_tokens, known, wd_rel.as_deref()) else {
                continue;
            };
            let named: Option<Vec<String>> = operands
                .iter()
                .map(|operand| {
                    if is_protected_path(&repo_root, operand) {
                        return None;
                    }
                    to_repo_relative(&repo_root, operand).filter(|rel| !rel.is_empty())
                })
                .collect();
            let Some(named) = named else {
                continue;
            };
            targets.extend(named);
        }

        if !grant.path_globs.is_empty()
            && repo_wide.is_none()
            && !grant
                .path_globs
                .iter()
                .any(|glob| stays_inside(&repo_root, &cmd_tokens, wd_rel.as_deref(), glob))
        {
            continue;
        }

        let matched_path_glob = if grant.path_globs.is_empty() {
            None
        } else if targets.is_empty() {
            // Repo-wide globs (`*`, `**`, `**/*`, `.`) cover repo-root commands
            // with no explicit path operand (protected paths were already
            // excluded above); narrower path globs like `src/**` require a
            // matching path operand or working_dir.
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
                path_globs: vec!["**".into()],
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
            ".git/gitpulse/lanes/handoffs.json",
            ".git/gitpulse/lanes/peers.json",
            ".git/gitpulse/lanes/statements.json",
            ".git/gitpulse/trace.key",
            ".git/gitpulse/campaign.key",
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
            "touch .codex/config.toml",
            "cp evil.toml .waylode/ci.toml",
            "touch .waylode/capability-grants.json",
            "touch .git/gitpulse/lanes/handoffs.json",
            "touch .git/gitpulse/lanes/peers.json",
            "touch .git/gitpulse/lanes/statements.json",
            "touch .git/gitpulse/trace.key",
            "touch .git/gitpulse/campaign.key",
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
    fn symlink_prefix_cannot_bypass_protected_or_outside_paths_for_nonexistent_targets() {
        use std::os::unix::fs::symlink;

        let repo = temp_repo();
        let repo_canon = repo.path().canonicalize().unwrap();
        let repo_str = repo_canon.to_str().unwrap();
        let src_dir = repo_canon.join("src");
        let docs_dir = repo_canon.join("docs");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&docs_dir).unwrap();

        let outside = tempfile::tempdir().unwrap();
        let outside_canon = outside.path().canonicalize().unwrap();
        let outside_ssh = outside_canon.join(".ssh");
        let outside_plain = outside_canon.join("plain");
        std::fs::create_dir_all(&outside_ssh).unwrap();
        std::fs::create_dir_all(&outside_plain).unwrap();

        // Symlinks under src/:
        // - src/outside -> $OUTSIDE/.ssh
        // - src/outside_plain -> $OUTSIDE/plain (non-credential outside dir)
        // - src/gitdir -> ../.git
        // - src/hooks_link -> ../.git/hooks
        // - src/docs_link -> ../docs (valid non-protected repo dir outside src/**)
        // - src/inner_dir (real) + src/inner_link -> inner_dir (valid inside src/**)
        symlink(&outside_ssh, src_dir.join("outside")).unwrap();
        symlink(&outside_plain, src_dir.join("outside_plain")).unwrap();
        symlink(Path::new("../.git"), src_dir.join("gitdir")).unwrap();
        symlink(Path::new("../.git/hooks"), src_dir.join("hooks_link")).unwrap();
        symlink(Path::new("../docs"), src_dir.join("docs_link")).unwrap();
        std::fs::create_dir_all(src_dir.join("inner_dir")).unwrap();
        symlink(Path::new("inner_dir"), src_dir.join("inner_link")).unwrap();

        // Grant covering src/** + touch.
        create_grant_at(
            repo_str,
            CreateGrantRequest {
                ttl_secs: 300,
                path_globs: vec!["src/**".into()],
                argv_prefixes: vec!["touch".into()],
                reason: "src touch grant".into(),
                granted_by: Some("tester".into()),
            },
            1_700_000_000,
        )
        .unwrap();

        // Non-existent files under symlinked directories targeting outside or .git must be protected
        // and must NOT match the grant.
        let abs_git_config = format!("{repo_str}/src/gitdir/config");
        let abs_git_hook = format!("{repo_str}/src/gitdir/hooks/new-pre-commit");
        let abs_outside_canary = format!("{repo_str}/src/outside/new-canary");
        let abs_outside_plain = format!("{repo_str}/src/outside_plain/new-canary");
        let abs_direct_outside = format!("{}/new-file", outside_plain.display());

        for candidate in [
            "src/outside/new-canary",
            "src/outside_plain/new-canary",
            "src/gitdir/config",
            "src/gitdir/hooks/new-pre-commit",
            "src/hooks_link/new-pre-commit",
            abs_git_config.as_str(),
            abs_git_hook.as_str(),
            abs_outside_canary.as_str(),
            abs_outside_plain.as_str(),
            abs_direct_outside.as_str(),
            "~/outside-file",
            "~",
        ] {
            assert!(
                is_protected_path(&repo_canon, candidate),
                "expected `{candidate}` to be treated as protected"
            );
            let cmd = format!("touch {candidate}");
            assert!(
                check_grant_match_at(repo_str, &cmd, None, 1_700_000_010)
                    .unwrap()
                    .is_none(),
                "expected `{cmd}` to NOT match src/** grant"
            );
        }

        // Symlink inside repo targeting another non-protected directory outside src/** must not
        // match src/** (to_repo_relative resolves it to docs/new-doc.md).
        assert!(!is_protected_path(&repo_canon, "src/docs_link/new-doc.md"));
        assert_eq!(
            to_repo_relative(&repo_canon, "src/docs_link/new-doc.md").as_deref(),
            Some("docs/new-doc.md")
        );
        assert!(
            check_grant_match_at(
                repo_str,
                "touch src/docs_link/new-doc.md",
                None,
                1_700_000_010
            )
            .unwrap()
            .is_none(),
            "symlink to docs/ should not match src/** grant"
        );

        // Regular file and symlink resolving strictly inside src/** MUST still match.
        let abs_ok = format!("{repo_str}/src/ok-canary");
        let abs_inner_link = format!("{repo_str}/src/inner_link/ok.rs");
        for ok_cmd in [
            "touch src/ok-canary".to_string(),
            "touch src/inner_link/ok.rs".to_string(),
            format!("touch {abs_ok}"),
            format!("touch {abs_inner_link}"),
        ] {
            assert!(
                check_grant_match_at(repo_str, &ok_cmd, None, 1_700_000_010)
                    .unwrap()
                    .is_some(),
                "expected valid command `{ok_cmd}` to match src/** grant"
            );
        }
    }

    /// `rm x.rs` in `docs` removes `docs/x.rs`, whatever a grant for `src` says.
    #[test]
    fn paths_are_read_from_the_directory_the_command_runs_in() {
        let repo = temp_repo();
        let root = repo.path().canonicalize().unwrap();
        let repo_str = root.to_str().unwrap();
        for dir in ["src/src", "docs/src", ".claude"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("docs/plain"), "").unwrap();
        create_grant_at(
            repo_str,
            CreateGrantRequest {
                granted_by: None,
                reason: "src only".into(),
                path_globs: vec!["src/**".into()],
                argv_prefixes: Vec::new(),
                ttl_secs: 3600,
            },
            1_700_000_000,
        )
        .unwrap();
        let granted = |command: &str, dir: Option<&str>| {
            check_grant_match_at(repo_str, command, dir, 1_700_000_010)
                .unwrap()
                .is_some()
        };
        assert!(granted("touch src/a.rs", None));
        assert!(
            !granted("touch src/a.rs", Some("docs")),
            "that is docs/src/a.rs"
        );
        assert!(granted("touch ./a.rs", Some("src")));
        assert!(granted("touch ../src/a.rs", Some("docs")));
        assert!(!granted("touch plain", Some("docs")), "that is docs/plain");
        assert!(!granted("touch ../../src/a.rs", Some("docs")), "outside");
        let absolute = root.join("docs");
        assert!(!granted("touch src/a.rs", absolute.to_str()));
        assert!(
            !granted("touch ../.claude/settings.json", Some("src")),
            "protected"
        );
        // As a shell takes it: an unquoted backslash there escapes what follows.
        let named = crate::test_support::canonical_slash_path(&root).unwrap();
        assert!(granted(
            &format!("touch {}/src/a.rs", named.display()),
            Some("docs")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_working_dir_and_hop_limit_fail_closed() {
        use std::os::unix::fs::symlink;

        let repo = temp_repo();
        let repo_canon = repo.path().canonicalize().unwrap();
        let repo_str = repo_canon.to_str().unwrap();
        let src_dir = repo_canon.join("src");
        let docs_dir = repo_canon.join("docs");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&docs_dir).unwrap();

        let outside = tempfile::tempdir().unwrap();
        let outside_canon = outside.path().canonicalize().unwrap();

        symlink(&outside_canon, src_dir.join("outside")).unwrap();
        symlink(Path::new("../.git/hooks"), src_dir.join("hooks_link")).unwrap();
        symlink(Path::new("../docs"), src_dir.join("docs_link")).unwrap();
        symlink(Path::new("loop_b"), src_dir.join("loop_a")).unwrap();
        symlink(Path::new("loop_a"), src_dir.join("loop_b")).unwrap();

        create_grant_at(
            repo_str,
            CreateGrantRequest {
                ttl_secs: 300,
                path_globs: vec!["src/**".into()],
                argv_prefixes: vec!["touch".into()],
                reason: "src files".into(),
                granted_by: None,
            },
            1_700_000_000,
        )
        .unwrap();

        assert!(
            check_grant_match_at(repo_str, "touch new.rs", Some("src"), 1_700_000_010)
                .unwrap()
                .is_some(),
            "the grant holds in the folder itself"
        );

        // Symlinked working_dir escaping repo (existing and non-existent subdir, relative and abs).
        let abs_outside_wd = format!("{repo_str}/src/outside");
        for bad_wd in [
            "src/outside",
            "src/outside/nonexistent",
            abs_outside_wd.as_str(),
            "src/loop_a",
            "src/loop_a/sub",
            "~/outside",
        ] {
            assert!(
                resolve_working_dir_relative(&repo_canon, Some(bad_wd)).is_err(),
                "expected working_dir `{bad_wd}` to be rejected"
            );
            assert!(
                check_grant_match_at(repo_str, "touch new.rs", Some(bad_wd), 1_700_000_010)
                    .unwrap()
                    .is_none(),
                "expected working_dir `{bad_wd}` to not match grant"
            );
        }

        // Symlinked working_dir pointing to protected .git/hooks fails closed.
        assert!(check_grant_match_at(
            repo_str,
            "touch new.rs",
            Some("src/hooks_link"),
            1_700_000_010
        )
        .unwrap()
        .is_none());

        // Symlinked working_dir pointing to docs/ resolves to "docs" and does not match src/**.
        assert_eq!(
            resolve_working_dir_relative(&repo_canon, Some("src/docs_link"))
                .unwrap()
                .as_deref(),
            Some("docs")
        );
        assert!(check_grant_match_at(
            repo_str,
            "touch new.rs",
            Some("src/docs_link"),
            1_700_000_010
        )
        .unwrap()
        .is_none());

        // Symlink loop in command target fails closed.
        assert!(is_protected_path(&repo_canon, "src/loop_a/file.rs"));
        assert!(to_repo_relative(&repo_canon, "src/loop_a/file.rs").is_none());
    }

    /// A grant that could never apply is refused when it is made, with what to do instead.
    #[test]
    fn a_grant_that_could_never_apply_is_refused_when_it_is_made() {
        let dir = temp_repo();
        let repo = dir.path().to_str().unwrap();
        let create = |globs: &[&str], prefixes: &[&str]| {
            create_grant_at(
                repo,
                CreateGrantRequest {
                    ttl_secs: 300,
                    path_globs: globs.iter().map(|g| g.to_string()).collect(),
                    argv_prefixes: prefixes.iter().map(|p| p.to_string()).collect(),
                    reason: "test".into(),
                    granted_by: None,
                },
                1_700_000_000,
            )
        };
        for (prefixes, named) in [
            (&["cargo test"][..], "cargo test"),
            (&["touch", "cargo"], "cargo"),
            (&["git push"], "git push"),
            (&["sh"], "sh"),
        ] {
            let err = create(&["src/**"], prefixes).unwrap_err();
            assert!(err.contains(&format!("`{named}`")), "{err}");
            assert!(err.contains("without a path glob"), "{err}");
        }
        assert!(list_active_grants_at(repo, 1_700_000_001)
            .unwrap()
            .is_empty());
        for (globs, prefixes) in [
            (&[][..], &["cargo test"][..]),
            (&["**"], &["cargo test"]),
            (&["src/**", "."], &["cargo test"]),
            (&["src/**"], &["touch", "git add", "git"]),
            (&["src/**"], &[]),
        ] {
            create(globs, prefixes).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_canonical_repo_root_alias_resolves_consistently() {
        use std::os::unix::fs::symlink;

        let repo = temp_repo();
        let repo_canon = repo.path().canonicalize().unwrap();
        std::fs::create_dir_all(repo_canon.join("src")).unwrap();
        symlink(Path::new("../.git"), repo_canon.join("src/gitdir")).unwrap();

        // Simulate macOS /var -> /private/var by accessing repo through a symlinked parent dir.
        let alias_parent = tempfile::tempdir().unwrap();
        let alias_repo = alias_parent.path().join("repo-alias");
        symlink(&repo_canon, &alias_repo).unwrap();

        let alias_ok = format!("{}/src/new-file.rs", alias_repo.display());
        let alias_git_cfg = format!("{}/src/gitdir/config", alias_repo.display());
        assert!(!is_protected_path(&alias_repo, "src/new-file.rs"));
        assert!(!is_protected_path(&alias_repo, &alias_ok));
        assert!(is_protected_path(&alias_repo, &alias_git_cfg));
        assert_eq!(
            to_repo_relative(&alias_repo, &alias_ok).as_deref(),
            Some("src/new-file.rs")
        );
    }

    /// A grant for a folder covers a command only when every place it writes is known.
    #[cfg(unix)]
    #[test]
    fn a_folder_grant_does_not_cover_a_command_that_may_write_elsewhere() {
        let repo = temp_repo();
        let root = repo.path().canonicalize().unwrap();
        let repo_str = root.to_str().unwrap();
        for dir in ["src/sub", "docs"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let grant = |globs: &[&str], prefixes: &[&str]| {
            create_grant_at(
                repo_str,
                CreateGrantRequest {
                    granted_by: None,
                    reason: "r".into(),
                    path_globs: globs.iter().map(|g| (*g).into()).collect(),
                    argv_prefixes: prefixes.iter().map(|p| (*p).into()).collect(),
                    ttl_secs: 3600,
                },
                1_700_000_000,
            )
            .unwrap()
        };
        let granted = |command: &str, dir: Option<&str>| {
            check_grant_match_at(repo_str, command, dir, 1_700_000_010)
                .unwrap()
                .is_some()
        };
        std::fs::create_dir_all(root.join("src/tree")).unwrap();
        std::fs::create_dir_all(root.join("src/sub/tree")).unwrap();
        // Copying the tree's contents here would write through the link.
        std::fs::create_dir_all(root.join("src/dest")).unwrap();
        std::fs::write(root.join("src/tree/out"), "").unwrap();
        std::os::unix::fs::symlink("../../docs/x", root.join("src/dest/out")).unwrap();
        for (name, to) in [("out", "../../docs/x"), ("new", "../../docs/not-yet")] {
            std::os::unix::fs::symlink(to, root.join("src/sub").join(name)).unwrap();
        }
        for file in ["src/out", "src/a", "src/a.rs", "docs/x"] {
            std::fs::write(root.join(file), "").unwrap();
        }
        let folder = grant(&["src/**", "src"], &[]);
        for (command, dir) in [
            ("rm src/{x,../docs/f}", None),
            ("touch src/a{,/../../docs/b}", None),
            ("rm src/*/f", None),
            ("rm src/[ab]", None),
            ("rm src/a?", None),
            ("touch new.rs ../src/a.rs", Some("docs")),
            ("touch src/a.rs new.rs", None),
            ("cp -t../docs a.rs", Some("src")),
            ("cp -tdocs src/a.rs", None),
            ("cp --target-directory=docs src/a.rs", None),
            ("cp --target-directory=new src/a.rs", None),
            ("dd if=src/a of=docs/b", None),
            ("dd if=a of=../docs/b", Some("src")),
            ("GIT_DIR=../x rm src/a.rs", None),
            ("rm -r . src/a.rs", None),
            // These write where they run, or do what the file says.
            ("unzip src/a.zip", None),
            ("tar -x -f src/a.tar", None),
            ("split src/big", None),
            ("patch -i src/a.patch", None),
            ("git apply src/a.patch", None),
            ("sh src/x.sh", None),
            ("src/x.sh", None),
            ("ln -s ../docs src/l", None),
            ("unzip ../src/a.zip", Some("docs")),
            // Running inside the folder does not keep a program there.
            ("unzip a.zip", Some("src")),
            ("sh -c x", Some("src")),
            ("python3 x.py", Some("src/sub")),
            ("git push", Some("src")),
            // The name it writes is there already and leads out of the folder.
            ("cp src/out src/sub", None),
            ("cp out sub", Some("src")),
            ("mv src/out src/sub/", None),
            ("cp -t src/sub src/out", None),
            ("cp --target-directory=src/sub src/out", None),
            ("cp -r src/tree src/sub", None),
            ("cp --parents src/out src/sub", None),
            ("cp -r src/tree/. src/dest", None),
            ("cp -r src/tree/ src/dest", None),
            ("cp src/a src/sub/out", None),
            ("touch src/sub/out", None),
            ("touch src/sub/new", None),
            ("tee src/sub/out", None),
            // Another person's home folder.
            ("touch ~root/x", Some("src")),
            ("touch src/a ~root", None),
            ("dd if=src/a of=~root/x", Some("src")),
        ] {
            assert!(!granted(command, dir), "{command} in {dir:?}");
        }
        for (command, dir) in [
            ("touch src/a.rs src/sub/new.rs", None),
            ("touch 'src/{a}.rs' \"src/b*.rs\"", None),
            ("rm -f src/a.rs", None),
            ("rm -r -f -- src/sub", None),
            ("cp --target-directory=src/sub src/a.rs", None),
            ("touch new.rs", Some("src")),
            ("touch ../src/a.rs", Some("docs")),
            ("touch src/a~", None),
            ("cp src/a.rs src/sub", None),
            ("cp -r src/tree src/new", None),
            ("mv src/a.rs src/sub/b.rs", None),
        ] {
            assert!(granted(command, dir), "{command} in {dir:?}");
        }
        revoke_grant(repo_str, &folder.id).unwrap();

        // The words a grant names are the ones a person read, so they are not operands.
        let named = grant(&["src/**"], &["rm -rf", "git add"]);
        // A saved grant may name programs that creating one now refuses for a folder.
        let mut saved = read_grants_raw(&root).unwrap();
        let last = saved.last_mut().unwrap();
        last.argv_prefixes
            .extend(["cargo test".to_string(), "tar -xf".to_string()]);
        write_grants_atomic(&root, &saved).unwrap();
        for (command, dir) in [
            ("git add src/a.rs", None),
            ("git add -A -- src", None),
            ("git add .", Some("src/sub")),
        ] {
            assert!(granted(command, dir), "{command} in {dir:?}");
        }
        for (command, dir) in [
            ("git add", Some("src")),
            ("git add -A", Some("src")),
            ("git add :/", Some("src")),
            ("git add ':(top)docs'", Some("src")),
            ("git add --pathspec-from-file=src/list", None),
            ("git add --pathspec-from-file src/list", None),
            ("git add docs/a", None),
        ] {
            assert!(!granted(command, dir), "{command} in {dir:?}");
        }
        assert!(!granted("tar -xf src/a.tar", None));
        assert!(granted("rm -rf src/sub", None));
        assert!(
            !granted("cargo test --lib", Some("src")),
            "a build writes elsewhere"
        );
        assert!(!granted("rm -rf src/sub docs", None));
        revoke_grant(repo_str, &named.id).unwrap();

        // A grant for the whole repository ends at the repository.
        grant(&["**"], &[]);
        assert!(granted("cp -r src docs/copy", None));
        for command in [
            "cp -t../elsewhere src/a",
            "dd if=src/a of=../b",
            "cp src/a {../b,c}",
            "touch ~root/x",
        ] {
            assert!(!granted(command, None), "{command}");
        }
    }

    /// Revives #114: a value attached to a short flag is a place, and the shell's globs,
    /// braces and `~` are never read as literal names.
    #[test]
    fn grant_parsing_and_path_containment_reject_known_bypass_vectors() {
        let repo = temp_repo();
        let root = repo.path().canonicalize().unwrap();
        let repo_str = root.to_str().unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("marker.txt"), "ok").unwrap();

        create_grant_at(
            repo_str,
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
        let granted = |command: &str, dir: Option<&str>| {
            check_grant_match_at(repo_str, command, dir, 1_700_000_010)
                .unwrap()
                .is_some()
        };

        for (command, dir) in [
            ("cp marker.txt .git/hooks/canary", None),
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
            // The flag's value has no separator in it, and is read from where the command runs.
            ("cp -thooks marker.txt", Some(".git")),
            ("cp -rthooks marker.txt", Some(".git")),
            ("cp -t.ssh marker.txt", None),
            ("cp -t.. marker.txt", None),
        ] {
            assert!(!granted(command, dir), "{command} in {dir:?}");
        }

        // Flags that hold only letters or a number, and places inside, are still covered.
        for (command, dir) in [
            ("cp -r src/a src/b", None),
            ("cp -rf src/a src/b", None),
            ("cp -tsrc marker.txt", None),
            ("cp marker.txt src/out.txt", None),
            ("cargo test --lib", None),
            ("cargo test -j8", None),
            ("git status -s", None),
        ] {
            assert!(granted(command, dir), "{command} in {dir:?}");
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let outside = tempfile::tempdir().unwrap();
            let escape_dir = root.join("escape_dir");
            symlink(outside.path(), &escape_dir).unwrap();
            // A name with `=` in it is still a name when it is attached to a flag.
            symlink(outside.path(), root.join("e=x")).unwrap();
            let abs_wd = escape_dir.to_string_lossy().into_owned();
            let abs_child_wd = escape_dir.join("new_sub").to_string_lossy().into_owned();
            let abs_cp = format!(
                "cp marker.txt {}",
                escape_dir.join("new_sub/file.txt").to_string_lossy()
            );
            for (command, dir) in [
                ("cp marker.txt out.txt", Some(abs_wd.as_str())),
                ("cp marker.txt out.txt", Some(abs_child_wd.as_str())),
                ("cp marker.txt out.txt", Some("escape_dir")),
                ("cp marker.txt escape_dir/new_sub/file.txt", None),
                ("cp -tescape_dir marker.txt", None),
                ("cp -rtescape_dir marker.txt", None),
                ("cp -te=x marker.txt", None),
                ("cp -rte=x marker.txt", None),
                (abs_cp.as_str(), None),
            ] {
                assert!(!granted(command, dir), "{command} in {dir:?}");
            }
        }
    }

    /// Revives the read-side check of #1325: the ledger is a file in the repository, so an
    /// entry is trusted only if creating it would have been allowed.
    #[test]
    fn a_saved_grant_that_could_not_have_been_created_covers_nothing() {
        let repo = temp_repo();
        let root = validate_repo_root(repo.path().to_str().unwrap()).unwrap();
        let repo_str = root.to_str().unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        let now = 1_700_000_000u64;

        let saved =
            |id: &str, created: u64, ttl: u64, expires: u64, globs: &[&str], argv: &[&str]| {
                CapabilityGrant {
                    id: id.into(),
                    repo_path: repo_str.to_owned(),
                    granted_by: "local-user".into(),
                    reason: "edited by hand".into(),
                    path_globs: globs.iter().map(|g| (*g).into()).collect(),
                    argv_prefixes: argv.iter().map(|p| (*p).into()).collect(),
                    created_at_epoch_secs: created,
                    expires_at_epoch_secs: expires,
                    created_at: epoch_secs_to_iso8601(created),
                    expires_at: epoch_secs_to_iso8601(expires),
                    ttl_secs: ttl,
                }
            };
        let far = now + MAX_TTL_SECS + 10;
        let refused = [
            saved("ttl", now, MAX_TTL_SECS + 1, now + 60, &["**"], &[]),
            saved("lifetime", now, 60, far, &["**"], &[]),
            saved("backwards", now + 60, 60, now + 30, &["**"], &[]),
            saved("protected", now, 60, now + 60, &[".git/**"], &[]),
            saved("outside", now, 60, now + 60, &["../**"], &[]),
            saved(
                "chain",
                now,
                60,
                now + 60,
                &[],
                &["touch src/a && rm -rf /"],
            ),
            saved("empty", now, 60, now + 60, &[], &[]),
            saved("", now, 60, now + 60, &["**"], &[]),
        ];
        for bad in refused {
            let id = bad.id.clone();
            write_grants_atomic(&root, &[bad]).unwrap();
            assert!(read_grants_raw(&root).unwrap().is_empty(), "{id:?}");
            assert!(
                check_grant_match_at(repo_str, "touch src/a.rs", None, now + 10)
                    .unwrap()
                    .is_none(),
                "{id:?}"
            );
        }

        // One dated in the future is not active until then, however short its lifetime.
        let later = saved("later", far, 60, far + 60, &["**"], &[]);
        let good = saved("good", now, 60, now + 60, &["**"], &[]);
        let unfit = saved("ttl", now, MAX_TTL_SECS + 1, now + 60, &["**"], &[]);
        write_grants_atomic(&root, &[later, good, unfit]).unwrap();
        let active = list_active_grants_at(repo_str, now + 10).unwrap();
        assert_eq!(
            active.iter().map(|g| g.id.as_str()).collect::<Vec<_>>(),
            ["good"]
        );
        let matched = check_grant_match_at(repo_str, "touch src/a.rs", None, now + 10)
            .unwrap()
            .expect("the valid grant still applies");
        assert_eq!(matched.grant_id, "good");

        // The next write drops what was left out, and a valid grant can still be revoked.
        assert!(revoke_grant(repo_str, "good").unwrap());
        let on_disk = std::fs::read_to_string(capability_grants_path(&root)).unwrap();
        assert!(!on_disk.contains("\"ttl\""), "{on_disk}");
    }
}
