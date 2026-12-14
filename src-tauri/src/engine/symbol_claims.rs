//! Plain-Git branch symbol claim manifests stored in `refs/notes/waylode-claims`.
//!
//! Privacy & transport invariants:
//! - Plain-Git only: reads and writes `refs/notes/waylode-claims` via `git_cli` helpers
//!   (no hosted relay, external database, or raw `std::process::Command`).
//! - Privacy preservation: stores only normalized repo-relative file paths and
//!   domain-separated SHA-256 symbol hashes (`sha256:<64-hex>`), never raw symbol names.
//! - Concurrency resilience: serializes each claim as compact single-line JSON so
//!   `git notes merge -s cat_sort_uniq` merges concurrent pushes losslessly, with
//!   bounded retry on non-fast-forward notes updates.
//! - Offline resilience: when the remote is unreachable during collision checks, falls
//!   back to local worktrees + cached notes and signals exit code `3` (`EXIT_INCOMPLETE`).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::codeintel;
use crate::engine::agent_bus::{scan_parallel_agent_radar, ParallelAgentRadarReport};
use crate::engine::git_cli::{git_text, git_text_network, git_with_stdin, validate_repo_git_safe};
use crate::insights::{collision_risk, CollisionRisk};
use crate::ipc_error::CommandError;

/// Shared Git notes ref storing privacy-safe branch symbol claims.
pub const CLAIMS_NOTES_REF: &str = "refs/notes/waylode-claims";

/// Temporary tracking ref used when fetching remote notes before `cat_sort_uniq` merge.
const CLAIMS_NOTES_REMOTE_REF: &str = "refs/notes/waylode-claims-remote";

/// Deterministic JSON schema identifier shared with DevCouncil PR Gate.
pub const CLAIMS_SCHEMA_VERSION: &str = "waylode.symbol_claims/v1";

/// Domain separation prefix shared with DevCouncil PR Gate (`HashSymbolKey`).
pub const SYMBOL_HASH_DOMAIN: &str = "waylode-symbol-claim-v1";

/// Exit code when remote notes sync could not complete (offline fallback).
pub const EXIT_INCOMPLETE: i32 = 3;

/// Default bounded retry count for concurrent `refs/notes/waylode-claims` pushes.
pub const DEFAULT_PUSH_RETRIES: usize = 5;

/// Failure threshold for `waylode collisions --fail-on` and `waylode-worktree radar --fail-on`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailOnLevel {
    None,
    File,
    Symbol,
    Any,
}

impl FailOnLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::File => "file",
            Self::Symbol => "symbol",
            Self::Any => "any",
        }
    }
}

impl FromStr for FailOnLevel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" | "off" => Ok(Self::None),
            "file" | "files" => Ok(Self::File),
            "symbol" | "symbols" => Ok(Self::Symbol),
            "any" | "all" => Ok(Self::Any),
            other => Err(format!(
                "invalid --fail-on value `{other}` (expected: none, file, symbol, or any)"
            )),
        }
    }
}

/// Deterministic, privacy-safe branch symbol claim stored under `refs/notes/waylode-claims`.
///
/// Serialized as compact single-line JSON so `git notes merge -s cat_sort_uniq`
/// can merge concurrent notes on the same commit without corruption.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchSymbolClaim {
    pub schema: String,
    pub branch: String,
    pub head_sha: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub salt: String,
    pub changed_files: Vec<String>,
    pub symbol_hashes: Vec<String>,
}

/// One overlapping peer branch detected from `refs/notes/waylode-claims`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteNoteCollision {
    pub peer_branch: String,
    pub peer_head_sha: String,
    pub overlapping_files: Vec<String>,
    pub overlapping_symbol_hashes: Vec<String>,
}

/// Combined local + remote-notes collision evaluation report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollisionCheckReport {
    pub ok: bool,
    pub fail_on: FailOnLevel,
    pub failed: bool,
    pub incomplete_remote_sync: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_sync_error: Option<String>,
    pub current_branch: String,
    pub head_sha: String,
    pub current_claim: BranchSymbolClaim,
    pub local_collision_risk: CollisionRisk,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_radar: Option<ParallelAgentRadarReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_radar_error: Option<String>,
    pub remote_collisions: Vec<RemoteNoteCollision>,
    pub notes_checked: usize,
    pub notes_skipped: usize,
}

/// Result of publishing the current branch's claim to `refs/notes/waylode-claims`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishClaimResult {
    pub ok: bool,
    pub branch: String,
    pub head_sha: String,
    pub changed_files_count: usize,
    pub symbol_hashes_count: usize,
    pub note_written: bool,
    pub pushed: bool,
    pub retries: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Result of pruning stale `refs/notes/waylode-claims` entries for merged/deleted branches.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PruneNotesResult {
    pub ok: bool,
    pub pruned_commits: Vec<String>,
    pub kept_commits: usize,
    pub pushed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Normalizes a repo-relative file path identically to DevCouncil's `NormalizeRepoPath`.
pub fn normalize_repo_path(path: &str) -> String {
    let mut s = path.trim().replace('\\', "/");
    while let Some(stripped) = s.strip_prefix("./") {
        s = stripped.to_string();
    }
    s
}

/// Computes the deterministic privacy-preserving symbol hash shared with DevCouncil PR Gate:
/// `"sha256:" + lowercase_hex(SHA-256("waylode-symbol-claim-v1\0" + salt + "\0" + normalized_path + "\0" + trimmed_qualified_name))`.
pub fn hash_symbol_key(salt: &str, file_path: &str, qualified_name: &str) -> String {
    let norm_path = normalize_repo_path(file_path);
    let norm_sym = qualified_name.trim();
    let mut hasher = Sha256::new();
    hasher.update(SYMBOL_HASH_DOMAIN.as_bytes());
    hasher.update([0u8]);
    hasher.update(salt.as_bytes());
    hasher.update([0u8]);
    hasher.update(norm_path.as_bytes());
    hasher.update([0u8]);
    hasher.update(norm_sym.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256:");
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Serializes a claim manifest as deterministic, compact single-line JSON.
pub fn serialize_claim(claim: &BranchSymbolClaim) -> Result<String, String> {
    let mut normalized = claim.clone();
    normalized.schema = CLAIMS_SCHEMA_VERSION.to_string();
    normalized.changed_files = normalized
        .changed_files
        .into_iter()
        .map(|p| normalize_repo_path(&p))
        .filter(|p| !p.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    normalized.symbol_hashes = normalized
        .symbol_hashes
        .into_iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    serde_json::to_string(&normalized).map_err(|e| format!("failed to serialize claim: {e}"))
}

/// Parses one or more `BranchSymbolClaim` manifests from a Git note body.
/// Supports both NDJSON lines (from `git notes merge -s cat_sort_uniq`) and
/// single pretty-printed JSON objects.
pub fn parse_claim_note(raw: &str) -> Result<Vec<BranchSymbolClaim>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    if let Ok(single) = serde_json::from_str::<BranchSymbolClaim>(trimmed) {
        if single.schema == CLAIMS_SCHEMA_VERSION {
            return Ok(vec![single]);
        }
        return Err(format!("unsupported claim schema `{}`", single.schema));
    }

    let mut claims = Vec::new();
    for line in trimmed.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parsed: BranchSymbolClaim =
            serde_json::from_str(line).map_err(|e| format!("invalid claim note JSON line: {e}"))?;
        if parsed.schema != CLAIMS_SCHEMA_VERSION {
            return Err(format!("unsupported claim schema `{}`", parsed.schema));
        }
        claims.push(parsed);
    }
    Ok(claims)
}

/// Resolves the current branch ref (e.g. `refs/heads/feat/x`) and HEAD commit SHA.
fn current_branch_and_head(repo: &Path) -> Result<(String, String), CommandError> {
    let head_sha = git_text(repo, &["rev-parse", "--verify", "HEAD^{commit}"])?
        .trim()
        .to_string();
    let branch = git_text(repo, &["symbolic-ref", "-q", "HEAD"])
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "HEAD".to_string());
    Ok((branch, head_sha))
}

/// Resolves a base commit SHA to diff the current branch against.
fn resolve_base_commit(repo: &Path, base_ref: Option<&str>, head_sha: &str) -> Option<String> {
    let candidates: Vec<String> = match base_ref {
        Some(explicit) if !explicit.trim().is_empty() => vec![explicit.trim().to_string()],
        _ => vec![
            "origin/main".to_string(),
            "main".to_string(),
            "origin/master".to_string(),
            "master".to_string(),
        ],
    };

    for cand in candidates {
        if let Ok(mb) = git_text(repo, &["merge-base", &cand, head_sha]) {
            let mb = mb.trim().to_string();
            if !mb.is_empty() && mb != head_sha {
                return Some(mb);
            }
        }
    }

    // Fallback for a single-branch repo: diff against parent commit if one exists.
    git_text(
        repo,
        &["rev-parse", "--verify", "--quiet", "HEAD~1^{commit}"],
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty() && s != head_sha)
}

/// Parses unified diff output (`git diff -U0`) into changed post-image line ranges
/// and hunk-context symbol hints per file.
fn parse_diff_hunks(
    diff_text: &str,
) -> (
    BTreeMap<String, Vec<(u32, u32)>>,
    BTreeMap<String, BTreeSet<String>>,
) {
    let mut ranges: BTreeMap<String, Vec<(u32, u32)>> = BTreeMap::new();
    let mut hints: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut current_file: Option<String> = None;

    for line in diff_text.lines() {
        if let Some(rest) = line.strip_prefix("+++ b/") {
            let norm = normalize_repo_path(rest);
            if !norm.is_empty() {
                current_file = Some(norm);
            }
            continue;
        }
        if line.starts_with("+++ /dev/null") {
            current_file = None;
            continue;
        }
        if let Some(rest) = line.strip_prefix("@@ ") {
            let Some(ref file) = current_file else {
                continue;
            };
            if let Some(end_idx) = rest.find(" @@") {
                let header_nums = &rest[..end_idx];
                let context = rest.get(end_idx + 3..).unwrap_or("").trim();
                if let Some((start, count)) = parse_plus_hunk_range(header_nums) {
                    let end = if count == 0 {
                        start
                    } else {
                        start.saturating_add(count.saturating_sub(1))
                    };
                    ranges.entry(file.clone()).or_default().push((start, end));
                }
                if let Some(sym) = extract_symbol_from_hunk_header(context) {
                    hints.entry(file.clone()).or_default().insert(sym);
                }
            }
            continue;
        }
        if let Some(added) = line.strip_prefix('+') {
            if added.starts_with("++") {
                continue;
            }
            let Some(ref file) = current_file else {
                continue;
            };
            if let Some(sym) = extract_symbol_from_hunk_header(added.trim()) {
                hints.entry(file.clone()).or_default().insert(sym);
            }
        }
    }

    (ranges, hints)
}

fn parse_plus_hunk_range(header: &str) -> Option<(u32, u32)> {
    for part in header.split_whitespace() {
        if let Some(plus) = part.strip_prefix('+') {
            if let Some((start_s, count_s)) = plus.split_once(',') {
                let start = start_s.parse::<u32>().ok()?;
                let count = count_s.parse::<u32>().ok()?;
                return Some((start, count));
            }
            let start = plus.parse::<u32>().ok()?;
            return Some((start, 1));
        }
    }
    None
}

/// Lightweight fallback symbol extractor for plain-Git repos without a built DevMap store.
fn extract_symbol_from_hunk_header(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') {
        return None;
    }
    let keywords = [
        "fn ",
        "func ",
        "def ",
        "function ",
        "class ",
        "struct ",
        "enum ",
        "trait ",
        "impl ",
        "interface ",
        "type ",
    ];
    for kw in keywords {
        if let Some(pos) = trimmed.find(kw) {
            let after = trimmed.get(pos + kw.len()..)?.trim_start();
            // For Go receiver methods like `func (r *Receiver) Method(...)`, skip receiver.
            let after = if kw == "func " && after.starts_with('(') {
                let close = after.find(')')?;
                after.get(close + 1..)?.trim_start()
            } else {
                after
            };
            let ident: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == ':' || *c == '.')
                .collect();
            let ident = ident.trim_matches(':').trim_matches('.');
            if !ident.is_empty() {
                return Some(ident.to_string());
            }
        }
    }
    None
}

/// Collects changed file paths and raw `(file_path, qualified_name)` symbol coordinates
/// for the current branch relative to `base_ref`, plus any uncommitted working tree edits.
pub fn collect_current_branch_footprint(
    repo: &Path,
    base_ref: Option<&str>,
) -> Result<(String, String, Vec<String>, Vec<(String, String)>), CommandError> {
    let (branch, head_sha) = current_branch_and_head(repo)?;
    let mut changed_files = BTreeSet::new();
    let mut diff_text = String::new();

    if let Some(base_sha) = resolve_base_commit(repo, base_ref, &head_sha) {
        let range = format!("{base_sha}..{head_sha}");
        if let Ok(names) = git_text(repo, &["diff", "--name-only", &range]) {
            for line in names.lines() {
                let norm = normalize_repo_path(line);
                if !norm.is_empty() {
                    changed_files.insert(norm);
                }
            }
        }
        if let Ok(patch) = git_text(repo, &["diff", "-U0", &range]) {
            diff_text.push_str(&patch);
            diff_text.push('\n');
        }
    }

    // Also include uncommitted working-tree changes so local pre-push / worktree checks see them.
    if let Ok(status_out) = git_text(repo, &["status", "--porcelain=v1", "-uall"]) {
        for line in status_out.lines() {
            if let Some(path_part) = line.get(3..) {
                let path = path_part
                    .split(" -> ")
                    .last()
                    .unwrap_or(path_part)
                    .trim_matches('"');
                let norm = normalize_repo_path(path);
                if !norm.is_empty() {
                    changed_files.insert(norm);
                }
            }
        }
    }
    if let Ok(wt_patch) = git_text(repo, &["diff", "-U0", "HEAD"]) {
        diff_text.push_str(&wt_patch);
    }

    let (hunk_ranges, hunk_hints) = parse_diff_hunks(&diff_text);
    let repo_str = repo.to_string_lossy();
    let mut symbols: BTreeSet<(String, String)> = BTreeSet::new();

    for file in &changed_files {
        let file_syms = codeintel::symbols_for_file(&repo_str, file, &head_sha);
        let mut matched_from_index = false;
        if file_syms.available && !file_syms.items.is_empty() {
            let file_ranges = hunk_ranges.get(file);
            for sym in &file_syms.items {
                let touches = match file_ranges {
                    Some(ranges) if !ranges.is_empty() => ranges
                        .iter()
                        .any(|&(s, e)| sym.span_start_line <= e && sym.span_end_line >= s),
                    _ => true,
                };
                if touches && !sym.qualified_name.trim().is_empty() {
                    symbols.insert((file.clone(), sym.qualified_name.trim().to_string()));
                    matched_from_index = true;
                }
            }
        }
        if !matched_from_index {
            if let Some(hints) = hunk_hints.get(file) {
                for sym in hints {
                    symbols.insert((file.clone(), sym.clone()));
                }
            }
        }
    }

    Ok((
        branch,
        head_sha,
        changed_files.into_iter().collect(),
        symbols.into_iter().collect(),
    ))
}

/// Builds the privacy-safe `BranchSymbolClaim` for the current branch.
pub fn build_current_branch_claim(
    repo: &Path,
    base_ref: Option<&str>,
    salt: &str,
) -> Result<BranchSymbolClaim, CommandError> {
    let (branch, head_sha, changed_files, symbols) =
        collect_current_branch_footprint(repo, base_ref)?;
    let symbol_hashes: Vec<String> = symbols
        .into_iter()
        .map(|(file, sym)| hash_symbol_key(salt, &file, &sym))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    Ok(BranchSymbolClaim {
        schema: CLAIMS_SCHEMA_VERSION.to_string(),
        branch,
        head_sha,
        salt: salt.to_string(),
        changed_files,
        symbol_hashes,
    })
}

/// Returns true if `remote` is configured in `repo`.
fn remote_exists(repo: &Path, remote: &str) -> bool {
    git_text(repo, &["remote", "get-url", remote]).is_ok()
}

/// Fetches `refs/notes/waylode-claims` from `remote` and merges it into the local
/// notes ref using `cat_sort_uniq`.
///
/// Returns:
/// - `Ok(true)` if remote notes were fetched and merged.
/// - `Ok(false)` if remote is reachable (or no remote is configured) but has no notes ref yet.
/// - `Err(reason)` if the remote is unreachable or fetch/merge failed.
pub fn fetch_claim_notes(repo: &Path, remote: &str) -> Result<bool, String> {
    if !remote_exists(repo, remote) {
        return Ok(false);
    }

    let refspec = format!("+{CLAIMS_NOTES_REF}:{CLAIMS_NOTES_REMOTE_REF}");
    match git_text_network(repo, &["fetch", "--no-tags", remote, &refspec]) {
        Ok(_) => {
            merge_fetched_notes(repo)?;
            Ok(true)
        }
        Err(err) => {
            let msg = err.into_message();
            let lower = msg.to_ascii_lowercase();
            // A reachable remote that has never had `refs/notes/waylode-claims` pushed
            // reports "couldn't find remote ref". That is clean, not an offline error.
            if lower.contains("couldn't find remote ref")
                || lower.contains("no such ref was fetched")
            {
                return Ok(false);
            }
            Err(msg)
        }
    }
}

fn merge_fetched_notes(repo: &Path) -> Result<(), String> {
    let has_local = git_text(
        repo,
        &["rev-parse", "--verify", "--quiet", CLAIMS_NOTES_REF],
    )
    .is_ok();
    if !has_local {
        let remote_oid = git_text(repo, &["rev-parse", "--verify", CLAIMS_NOTES_REMOTE_REF])
            .map_err(CommandError::into_message)?;
        git_text(repo, &["update-ref", CLAIMS_NOTES_REF, remote_oid.trim()])
            .map_err(CommandError::into_message)?;
        return Ok(());
    }
    git_text(
        repo,
        &[
            "notes",
            "--ref",
            CLAIMS_NOTES_REF,
            "merge",
            "-s",
            "cat_sort_uniq",
            CLAIMS_NOTES_REMOTE_REF,
        ],
    )
    .map_err(CommandError::into_message)?;
    Ok(())
}

/// Reads active remote branch claims from `refs/notes/waylode-claims`.
///
/// Returns `(claims, notes_checked, notes_skipped)`.
pub fn read_active_remote_claims(
    repo: &Path,
    remote: &str,
    exclude_branch: Option<&str>,
    exclude_head: Option<&str>,
) -> (Vec<BranchSymbolClaim>, usize, usize) {
    if git_text(
        repo,
        &["rev-parse", "--verify", "--quiet", CLAIMS_NOTES_REF],
    )
    .is_err()
    {
        return (Vec::new(), 0, 0);
    }

    let prefix = format!("refs/remotes/{remote}/");
    let Ok(refs_out) = git_text(
        repo,
        &["for-each-ref", "--format=%(refname) %(objectname)", &prefix],
    ) else {
        return (Vec::new(), 0, 0);
    };

    let exclude_short = exclude_branch
        .and_then(|b| b.strip_prefix("refs/heads/"))
        .or(exclude_branch);

    let mut seen_shas = HashSet::new();
    let mut claims = Vec::new();
    let mut notes_checked = 0usize;
    let mut notes_skipped = 0usize;

    for line in refs_out.lines() {
        let mut parts = line.split_whitespace();
        let (Some(ref_name), Some(sha)) = (parts.next(), parts.next()) else {
            continue;
        };
        if ref_name.ends_with("/HEAD") {
            continue;
        }
        let remote_branch = ref_name.strip_prefix(&prefix).unwrap_or(ref_name);
        if matches!(remote_branch, "main" | "master") {
            continue;
        }
        if exclude_short == Some(remote_branch) {
            continue;
        }
        if exclude_head == Some(sha) {
            continue;
        }
        if !seen_shas.insert(sha.to_string()) {
            continue;
        }

        notes_checked += 1;
        let Ok(raw_note) = git_text(repo, &["notes", "--ref", CLAIMS_NOTES_REF, "show", sha])
        else {
            continue;
        };
        match parse_claim_note(&raw_note) {
            Ok(mut parsed) => {
                for c in &mut parsed {
                    if c.head_sha.is_empty() {
                        c.head_sha = sha.to_string();
                    }
                    if c.branch.is_empty() {
                        c.branch = ref_name.to_string();
                    }
                }
                claims.extend(parsed);
            }
            Err(_) => {
                notes_skipped += 1;
            }
        }
    }

    (claims, notes_checked, notes_skipped)
}

/// Writes `claim` to `refs/notes/waylode-claims` on `claim.head_sha` and optionally
/// pushes `refs/notes/waylode-claims` to `remote` with `cat_sort_uniq` merge & retry.
pub fn publish_branch_claim(
    repo: &Path,
    remote: &str,
    claim: &BranchSymbolClaim,
    push: bool,
    max_retries: usize,
) -> PublishClaimResult {
    let payload = match serialize_claim(claim) {
        Ok(s) => s,
        Err(err) => {
            return PublishClaimResult {
                ok: false,
                branch: claim.branch.clone(),
                head_sha: claim.head_sha.clone(),
                changed_files_count: claim.changed_files.len(),
                symbol_hashes_count: claim.symbol_hashes.len(),
                note_written: false,
                pushed: false,
                retries: 0,
                error: Some(err),
            };
        }
    };

    let note_stdin = format!("{payload}\n");
    if let Err(err) = git_with_stdin(
        repo,
        &[
            "notes",
            "--ref",
            CLAIMS_NOTES_REF,
            "add",
            "-f",
            "-F",
            "-",
            &claim.head_sha,
        ],
        note_stdin.as_bytes(),
    ) {
        return PublishClaimResult {
            ok: false,
            branch: claim.branch.clone(),
            head_sha: claim.head_sha.clone(),
            changed_files_count: claim.changed_files.len(),
            symbol_hashes_count: claim.symbol_hashes.len(),
            note_written: false,
            pushed: false,
            retries: 0,
            error: Some(err.into_message()),
        };
    }

    if !push || !remote_exists(repo, remote) {
        return PublishClaimResult {
            ok: true,
            branch: claim.branch.clone(),
            head_sha: claim.head_sha.clone(),
            changed_files_count: claim.changed_files.len(),
            symbol_hashes_count: claim.symbol_hashes.len(),
            note_written: true,
            pushed: false,
            retries: 0,
            error: None,
        };
    }

    let attempts = max_retries.max(1);
    let mut last_error = None;
    for attempt in 0..attempts {
        match git_text_network(repo, &["push", "--no-verify", remote, CLAIMS_NOTES_REF]) {
            Ok(_) => {
                return PublishClaimResult {
                    ok: true,
                    branch: claim.branch.clone(),
                    head_sha: claim.head_sha.clone(),
                    changed_files_count: claim.changed_files.len(),
                    symbol_hashes_count: claim.symbol_hashes.len(),
                    note_written: true,
                    pushed: true,
                    retries: attempt,
                    error: None,
                };
            }
            Err(err) => {
                let msg = err.into_message();
                last_error = Some(msg.clone());
                let lower = msg.to_ascii_lowercase();
                let is_non_ff = lower.contains("non-fast-forward")
                    || lower.contains("fetch first")
                    || lower.contains("rejected");
                if !is_non_ff || attempt + 1 == attempts {
                    break;
                }
                if let Err(merge_err) = fetch_claim_notes(repo, remote) {
                    last_error = Some(merge_err);
                    break;
                }
            }
        }
    }

    PublishClaimResult {
        ok: false,
        branch: claim.branch.clone(),
        head_sha: claim.head_sha.clone(),
        changed_files_count: claim.changed_files.len(),
        symbol_hashes_count: claim.symbol_hashes.len(),
        note_written: true,
        pushed: false,
        retries: attempts.saturating_sub(1),
        error: last_error,
    }
}

/// Prunes notes in `refs/notes/waylode-claims` whose annotated commit is no longer
/// the tip of any active local or remote branch (excluding default branch tips).
pub fn prune_stale_claim_notes(
    repo: &Path,
    remote: &str,
    push: bool,
    max_retries: usize,
) -> PruneNotesResult {
    if git_text(
        repo,
        &["rev-parse", "--verify", "--quiet", CLAIMS_NOTES_REF],
    )
    .is_err()
    {
        return PruneNotesResult {
            ok: true,
            pruned_commits: Vec::new(),
            kept_commits: 0,
            pushed: false,
            error: None,
        };
    }

    let list_out = match git_text(repo, &["notes", "--ref", CLAIMS_NOTES_REF, "list"]) {
        Ok(out) => out,
        Err(err) => {
            return PruneNotesResult {
                ok: false,
                pruned_commits: Vec::new(),
                kept_commits: 0,
                pushed: false,
                error: Some(err.into_message()),
            };
        }
    };

    let mut active_tips = HashSet::new();
    let remote_prefix = format!("refs/remotes/{remote}/");
    for pattern in ["refs/heads/", remote_prefix.as_str()] {
        if let Ok(refs) = git_text(
            repo,
            &["for-each-ref", "--format=%(refname) %(objectname)", pattern],
        ) {
            for line in refs.lines() {
                let mut parts = line.split_whitespace();
                let (Some(ref_name), Some(sha)) = (parts.next(), parts.next()) else {
                    continue;
                };
                if ref_name.ends_with("/HEAD") {
                    continue;
                }
                let short = ref_name
                    .strip_prefix("refs/heads/")
                    .or_else(|| ref_name.strip_prefix(&remote_prefix))
                    .unwrap_or(ref_name);
                if matches!(short, "main" | "master") {
                    continue;
                }
                active_tips.insert(sha.to_string());
            }
        }
    }

    let mut pruned = Vec::new();
    let mut kept = 0usize;
    for line in list_out.lines() {
        let mut parts = line.split_whitespace();
        let (Some(_note_blob), Some(target_commit)) = (parts.next(), parts.next()) else {
            continue;
        };
        if active_tips.contains(target_commit) {
            kept += 1;
            continue;
        }
        if git_text(
            repo,
            &["notes", "--ref", CLAIMS_NOTES_REF, "remove", target_commit],
        )
        .is_ok()
        {
            pruned.push(target_commit.to_string());
        }
    }
    pruned.sort();

    let mut pushed = false;
    let mut push_err = None;
    if push && !pruned.is_empty() && remote_exists(repo, remote) {
        let attempts = max_retries.max(1);
        for attempt in 0..attempts {
            match git_text_network(repo, &["push", "--no-verify", remote, CLAIMS_NOTES_REF]) {
                Ok(_) => {
                    pushed = true;
                    push_err = None;
                    break;
                }
                Err(err) => {
                    let msg = err.into_message();
                    push_err = Some(msg.clone());
                    let lower = msg.to_ascii_lowercase();
                    let is_non_ff = lower.contains("non-fast-forward")
                        || lower.contains("fetch first")
                        || lower.contains("rejected");
                    if !is_non_ff || attempt + 1 == attempts {
                        break;
                    }
                    if let Err(merge_err) = fetch_claim_notes(repo, remote) {
                        push_err = Some(merge_err);
                        break;
                    }
                    // Re-remove pruned commits after merge if they were re-introduced.
                    for sha in &pruned {
                        let _ =
                            git_text(repo, &["notes", "--ref", CLAIMS_NOTES_REF, "remove", sha]);
                    }
                }
            }
        }
    }

    PruneNotesResult {
        ok: push_err.is_none(),
        pruned_commits: pruned,
        kept_commits: kept,
        pushed,
        error: push_err,
    }
}

/// Evaluates local worktree collisions (`insights::collision_risk`,
/// `agent_bus::scan_parallel_agent_radar`) and fetched/cached `refs/notes/waylode-claims`
/// records, returning `(report, exit_code)`.
///
/// Exit codes:
/// - `0`: clean (or `--fail-on none`)
/// - `1`: `--fail-on` threshold met
/// - `3`: offline / incomplete remote notes sync (when no `--fail-on` collision triggered)
pub fn evaluate_collisions(
    repo_path: &str,
    fail_on: FailOnLevel,
    remote: &str,
    fetch: bool,
    salt: &str,
) -> Result<(CollisionCheckReport, i32), CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    let repo_str = repo.to_string_lossy().into_owned();

    let mut incomplete_remote_sync = false;
    let mut remote_sync_error = None;
    if fetch {
        if let Err(err) = fetch_claim_notes(&repo, remote) {
            incomplete_remote_sync = true;
            remote_sync_error = Some(err);
        }
    }

    let (current_branch, head_sha, current_files, current_symbols) =
        collect_current_branch_footprint(&repo, None)?;
    let current_claim = BranchSymbolClaim {
        schema: CLAIMS_SCHEMA_VERSION.to_string(),
        branch: current_branch.clone(),
        head_sha: head_sha.clone(),
        salt: salt.to_string(),
        changed_files: current_files.clone(),
        symbol_hashes: current_symbols
            .iter()
            .map(|(file, sym)| hash_symbol_key(salt, file, sym))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
    };

    let local_collision_risk = collision_risk(&repo_str);
    let (local_radar, local_radar_error) = match scan_parallel_agent_radar(&repo_str) {
        Ok(r) => (Some(r), None),
        Err(e) => (None, Some(e.into_message())),
    };

    let (peer_claims, notes_checked, notes_skipped) =
        read_active_remote_claims(&repo, remote, Some(&current_branch), Some(&head_sha));

    let current_file_set: HashSet<&str> = current_files.iter().map(String::as_str).collect();
    let mut hashes_by_salt: BTreeMap<String, HashSet<String>> = BTreeMap::new();
    let mut remote_collisions = Vec::new();

    for peer in peer_claims {
        let overlapping_files: Vec<String> = peer
            .changed_files
            .iter()
            .map(|p| normalize_repo_path(p))
            .filter(|p| current_file_set.contains(p.as_str()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let local_hashes = hashes_by_salt.entry(peer.salt.clone()).or_insert_with(|| {
            current_symbols
                .iter()
                .map(|(file, sym)| hash_symbol_key(&peer.salt, file, sym))
                .collect()
        });

        let overlapping_symbol_hashes: Vec<String> = peer
            .symbol_hashes
            .iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| local_hashes.contains(h))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        if !overlapping_files.is_empty() || !overlapping_symbol_hashes.is_empty() {
            remote_collisions.push(RemoteNoteCollision {
                peer_branch: peer.branch,
                peer_head_sha: peer.head_sha,
                overlapping_files,
                overlapping_symbol_hashes,
            });
        }
    }

    remote_collisions.sort_by(|a, b| {
        a.peer_branch
            .cmp(&b.peer_branch)
            .then_with(|| a.peer_head_sha.cmp(&b.peer_head_sha))
    });

    let has_local_file_collision = local_collision_risk.overlapping_files > 0
        || local_collision_risk.shared_worktree_files > 0
        || local_radar.as_ref().is_some_and(|r| {
            r.claim_conflicts
                .iter()
                .any(|c| !c.overlapping_files.is_empty())
                || r.odb_merge_conflicts.iter().any(|c| c.state == "conflict")
        });
    let has_remote_file_collision = remote_collisions
        .iter()
        .any(|c| !c.overlapping_files.is_empty());

    let has_local_symbol_collision = local_radar.as_ref().is_some_and(|r| {
        r.claim_conflicts
            .iter()
            .any(|c| !c.overlapping_symbols.is_empty())
            || !r.semantic_conflicts.is_empty()
    });
    let has_remote_symbol_collision = remote_collisions
        .iter()
        .any(|c| !c.overlapping_symbol_hashes.is_empty());

    let failed = match fail_on {
        FailOnLevel::None => false,
        FailOnLevel::File => has_local_file_collision || has_remote_file_collision,
        FailOnLevel::Symbol => has_local_symbol_collision || has_remote_symbol_collision,
        FailOnLevel::Any => {
            has_local_file_collision
                || has_remote_file_collision
                || has_local_symbol_collision
                || has_remote_symbol_collision
        }
    };

    let exit_code = if failed {
        1
    } else if incomplete_remote_sync {
        EXIT_INCOMPLETE
    } else {
        0
    };

    let report = CollisionCheckReport {
        ok: exit_code == 0,
        fail_on,
        failed,
        incomplete_remote_sync,
        remote_sync_error,
        current_branch,
        head_sha,
        current_claim,
        local_collision_risk,
        local_radar,
        local_radar_error,
        remote_collisions,
        notes_checked,
        notes_skipped,
    };

    Ok((report, exit_code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_symbol_key_matches_cross_repo_vector() {
        let h1 = hash_symbol_key("", "src/lib.rs", "pkg::compute");
        let h2 = hash_symbol_key("", "./src\\lib.rs", "  pkg::compute  ");
        assert_eq!(h1, h2);
        assert_eq!(
            h1,
            "sha256:f3e8937277a7230bc1dd1747afd4d529b4b99399b410ea317c65fc219d97d252"
        );
        let salted = hash_symbol_key("repo-salt-1", "src/lib.rs", "pkg::compute");
        assert_ne!(salted, h1);
        assert!(!h1.contains("compute"));
        assert!(!salted.contains("compute"));
    }

    #[test]
    fn parse_claim_note_handles_cat_sort_uniq_ndjson() {
        let c1 = BranchSymbolClaim {
            schema: CLAIMS_SCHEMA_VERSION.to_string(),
            branch: "refs/heads/feat/a".to_string(),
            head_sha: "1".repeat(40),
            salt: String::new(),
            changed_files: vec!["src/a.rs".to_string()],
            symbol_hashes: vec![hash_symbol_key("", "src/a.rs", "a::foo")],
        };
        let c2 = BranchSymbolClaim {
            schema: CLAIMS_SCHEMA_VERSION.to_string(),
            branch: "refs/heads/feat/b".to_string(),
            head_sha: "1".repeat(40),
            salt: "s1".to_string(),
            changed_files: vec!["src/b.rs".to_string()],
            symbol_hashes: vec![hash_symbol_key("s1", "src/b.rs", "b::bar")],
        };
        let merged = format!(
            "{}\n{}\n",
            serialize_claim(&c1).expect("serialize c1"),
            serialize_claim(&c2).expect("serialize c2")
        );
        let parsed = parse_claim_note(&merged).expect("parse merged note");
        assert_eq!(parsed.len(), 2);
    }

    #[test]
    fn fail_on_level_parses_all_variants() {
        assert_eq!(FailOnLevel::from_str("none"), Ok(FailOnLevel::None));
        assert_eq!(FailOnLevel::from_str("file"), Ok(FailOnLevel::File));
        assert_eq!(FailOnLevel::from_str("symbol"), Ok(FailOnLevel::Symbol));
        assert_eq!(FailOnLevel::from_str("any"), Ok(FailOnLevel::Any));
        assert!(FailOnLevel::from_str("invalid").is_err());
    }
}
