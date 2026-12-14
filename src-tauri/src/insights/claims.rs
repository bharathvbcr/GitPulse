//! Bounded file claims for one repository.
//!
//! A claim says who intends to edit a path, or who the edit hook just let
//! through. It is not a git change: the file lives under
//! `<git-common-dir>/gitpulse/file-claims.jsonl`, beside the lane bus, and
//! nothing here updates a ref, an index, or a worktree file. There is no MCP
//! write. Declared claims are recorded when a run starts from a card's
//! planned files. Observed claims are recorded by the edit hook.
//!
//! # Store discipline
//!
//! * Every row is one `write(2)` of a buffer that already ends in `\n`, so a
//!   kill between "the row" and "its newline" cannot happen. If a writer died
//!   anyway (a full disk, a power loss) it leaves a fragment with no newline.
//! * Readers take no lock. They skip a line that does not parse or is not
//!   terminated, count it, and report the count as degraded: one bad line is
//!   never a whole-store failure, and never reads as clean.
//! * Reads never write. The tools that read the store are advertised
//!   read-only, so a degraded store is reported and left exactly as it is.
//! * Appends take a shared lock and touch nothing but the end of the file, so
//!   concurrent hooks do not queue behind one another and no append can cut
//!   into another's row. A fragment is therefore never closed or repaired under
//!   the shared lock: what the file ends with there may be a row another
//!   process is writing.
//! * Only a compaction or repair takes the exclusive lock, and it is the only
//!   thing that drops a fragment: under that lock no append is in flight, so
//!   whatever follows the last newline is a dead writer's. An append that finds
//!   the file ending mid-line, a write whose caller read the store degraded (the
//!   edit hook), and a declared claim each try that repair first, without
//!   waiting. If the lock is not free the claim is appended anyway and the
//!   repair is left for the next writer; a row appended straight after a
//!   fragment shares its line, so a crash costs the fragment and that one row,
//!   and the reader counts the line. A quiet repository with a bad line mid-file
//!   stays honestly degraded until the next claim write.
//! * A compaction reads the store through one handle and takes that handle's
//!   own device and inode, and its last complete line, as what it was made
//!   from. It keeps that handle open until it is done, so the inode number
//!   cannot be given to another file meanwhile. The new file is written beside the store before the exclusive lock
//!   is asked for; under it the file at the path must still be that file, and
//!   whatever was appended since is copied on before the rename. If it is not
//!   that file, nothing is copied and the claim is simply appended.
//! * Compaction is rare by design. It starts when the file passes
//!   [`COMPACT_BYTES_PER_ROW`] bytes per row of cap. It drops expired and
//!   duplicate rows, keeps every live row up to the cap, and leaves at most
//!   three quarters of the starting size, so the next one is thousands of
//!   appends away. Live rows past the cap or that size are the oldest to go,
//!   are logged, and are written into the file as a count the next read adds
//!   to `dropped` until it is older than the TTL.
//! * Nothing is fsynced. A claim is advisory and expires in minutes; a lost
//!   tail after a crash is the same as the claim never having been made, and
//!   a sync on every hook write is what put it over its latency budget.
//!
//! A missing file is an empty store. Any other read or write failure is an
//! error, so a caller can refuse to treat it as a clean result. Claims are
//! recorded and read only for a repository GitPulse trusts.

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// How many live claims one repository keeps. Older rows are dropped first.
pub const DEFAULT_CAP: usize = 4096;
/// How long a claim still names a holder. Tests pass their own clock.
pub const DEFAULT_TTL_MS: u64 = 30 * 60 * 1000;
/// A store larger than this is read from its tail and compacted at the next
/// append. It is never read whole.
const MAX_STORE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 2048;
const MAX_FIELD_BYTES: usize = 4096;
/// A real row is about 310 bytes. The file is compacted when it passes this
/// many bytes per row of cap, which leaves room for roughly 1.6 caps of rows
/// before a rewrite.
const COMPACT_BYTES_PER_ROW: u64 = 512;
/// How long a shared or exclusive claim lock may be waited for. The hook's
/// whole budget is eight seconds; this is deliberately not widened.
const LOCK_WAIT_MS: u64 = 20;

pub const FILE_CLAIM_SCHEMA_VERSION: u32 = 1;

/// Deterministic `run_id` prefix for claims inferred by the passive worktree
/// observer (e.g. `inferred:codex:1234` or `inferred:shared:<worktree>`).
/// Stored as `ClaimSource::Declared` so `FILE_CLAIM_SCHEMA_VERSION` stays `1`.
pub const INFERRED_RUN_PREFIX: &str = "inferred:";

/// Deterministic `run_id` prefix used when multiple hookless agents share one
/// worktree and attribution is explicitly marked ambiguous.
pub const INFERRED_SHARED_PREFIX: &str = "inferred:shared:";

/// Returns true when `claim` was generated by the passive worktree observer.
pub fn is_inferred_claim(claim: &FileClaim) -> bool {
    claim.source == ClaimSource::Declared
        && claim
            .run_id
            .as_deref()
            .is_some_and(|run| run.starts_with(INFERRED_RUN_PREFIX))
}

/// Returns true when `claim` is an ambiguous shared-worktree inferred claim.
pub fn is_inferred_shared_claim(claim: &FileClaim) -> bool {
    claim.source == ClaimSource::Declared
        && claim
            .run_id
            .as_deref()
            .is_some_and(|run| run.starts_with(INFERRED_SHARED_PREFIX))
}

#[derive(Serialize)]
struct VersionedClaimLine<'a> {
    v: u32,
    #[serde(flatten)]
    claim: &'a FileClaim,
}

fn serialize_claim_line(claim: &FileClaim) -> Result<String, String> {
    serde_json::to_string(&VersionedClaimLine {
        v: FILE_CLAIM_SCHEMA_VERSION,
        claim,
    })
    .map_err(|error| error.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimSource {
    Declared,
    Observed,
}

/// One claim. `path` is repo-relative. `worktree` is the checkout it belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileClaim {
    pub source: ClaimSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub path: String,
    pub worktree: String,
    pub ts_ms: u64,
    /// Absolute cwd the hook reported, when this claim is what attribution
    /// should prefer over the process table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// What a read found: the live rows, and how many lines it could not use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreRead {
    pub rows: Vec<FileClaim>,
    /// Lines that were unparsable, unterminated or oversized, plus the cut
    /// head of a store read from its tail. Non-zero is degraded, not clean.
    pub skipped: usize,
    /// Valid JSON claim lines stamped with a newer schema version
    /// (`v > FILE_CLAIM_SCHEMA_VERSION`) that this build preserved on disk but
    /// cannot interpret. Non-zero is degraded, not clean.
    pub future_rows: usize,
    /// Live claims past the cap that this read did not keep. They are the
    /// oldest; a non-zero count is degraded, not a complete list.
    pub dropped: usize,
    /// The repository is not trusted, so nothing was read and nothing may be
    /// said about claims there. Distinct from an empty store.
    pub untrusted: bool,
}

impl StoreRead {
    /// The degraded reading of this read, or `None` when every line was used
    /// and every live claim was kept.
    pub fn degraded(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.skipped > 0 {
            parts.push(format!(
                "{} unreadable claim line{} skipped",
                self.skipped,
                if self.skipped == 1 { "" } else { "s" }
            ));
        }
        if self.future_rows > 0 {
            parts.push(format!(
                "{} newer-schema claim line{} unreadable by this build",
                self.future_rows,
                if self.future_rows == 1 { "" } else { "s" }
            ));
        }
        if self.dropped > 0 {
            parts.push(format!(
                "{} older live claim{} past the store cap not kept",
                self.dropped,
                if self.dropped == 1 { "" } else { "s" }
            ));
        }
        (!parts.is_empty()).then(|| parts.join("; "))
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

pub fn store_path(git_common_dir: &Path) -> PathBuf {
    git_common_dir.join("gitpulse").join("file-claims.jsonl")
}

fn git_common(repo: &Path) -> Result<PathBuf, String> {
    crate::engine::git_cli::resolve_git_common_dir(repo).map_err(|error| error.into_message())
}

/// Whether claims may be read or written for `worktree`.
///
/// `Ok(false)` is an untrusted repository: the hook must not create files
/// under its `.git`, and nothing is said about claims there. Any other trust
/// failure is an error, so it is never read as "untrusted, nothing to report".
pub fn admitted(worktree: &Path) -> Result<bool, String> {
    admitted_by(crate::repository_trust::require(worktree))
}

/// [`admitted`] for a READ of the claims: a repository allowed automatically
/// (nothing in its Git setup runs code) may be read, never written to.
fn admitted_for_read(worktree: &Path) -> Result<bool, String> {
    admitted_by(crate::repository_trust::require_git_safe(worktree))
}

fn admitted_by(verdict: Result<(), crate::ipc_error::CommandError>) -> Result<bool, String> {
    match verdict {
        Ok(()) => Ok(true),
        Err(error) if crate::repository_trust::refused(error.message()) => Ok(false),
        Err(error) => Err(error.into_message()),
    }
}

/// Repo-relative path, or why it cannot be claimed.
pub fn normalize_rel(path: &str) -> Result<String, String> {
    let path = path.trim().replace('\\', "/");
    if path.is_empty() || path.starts_with('/') || path.contains('\0') {
        return Err("a claim path has to be repo-relative".into());
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err("a claim path has to stay inside the repository".into());
        }
        parts.push(part);
    }
    if parts.is_empty() {
        return Err("a claim path is empty".into());
    }
    let joined = parts.join("/");
    if joined.len() > MAX_FIELD_BYTES {
        return Err("a claim path is too long".into());
    }
    Ok(joined)
}

fn bounded(value: &str, what: &str) -> Result<(), String> {
    if value.len() > MAX_FIELD_BYTES || value.chars().any(|c| c.is_control()) {
        return Err(format!("{what} is too long or spans lines"));
    }
    Ok(())
}

fn validate(claim: &FileClaim) -> Result<(), String> {
    normalize_rel(&claim.path)?;
    bounded(&claim.worktree, "a claim worktree")?;
    if claim.worktree.is_empty() {
        return Err("a claim needs the worktree it belongs to".into());
    }
    match claim.source {
        ClaimSource::Observed => {
            let session = claim.session_id.as_deref().unwrap_or("");
            if session.is_empty() {
                return Err("an observed claim needs a session_id".into());
            }
            bounded(session, "a claim session_id")?;
        }
        ClaimSource::Declared => {
            let run = claim.run_id.as_deref().unwrap_or("");
            if run.is_empty() {
                return Err("a declared claim needs a run_id".into());
            }
            bounded(run, "a claim run_id")?;
        }
    }
    if let Some(cwd) = &claim.cwd {
        bounded(cwd, "a claim cwd")?;
    }
    Ok(())
}

/// The newest hook cwd recorded for `session_id`, if one is still in `rows`.
pub fn last_claimed_cwd<'a>(rows: &'a [FileClaim], session_id: &str) -> Option<&'a str> {
    if session_id.is_empty() {
        return None;
    }
    rows.iter().rev().find_map(|claim| {
        if claim.session_id.as_deref() != Some(session_id) {
            return None;
        }
        claim.cwd.as_deref().filter(|cwd| !cwd.is_empty())
    })
}

/// Active claims for the repository that contains `worktree`. A missing store
/// is empty, and so is an untrusted repository's. Anything else the store
/// could not do is an error.
pub fn read_for_worktree(worktree: &Path, now_ms: u64) -> Result<StoreRead, String> {
    if !admitted_for_read(worktree)? {
        return Ok(StoreRead {
            untrusted: true,
            ..StoreRead::default()
        });
    }
    let common = git_common(worktree)?;
    read_store(&store_path(&common), now_ms, DEFAULT_TTL_MS, DEFAULT_CAP)
}

/// Active claims for the repository that contains `worktree`, combining
/// `file-claims.jsonl` with live lane claims from
/// `<git-common-dir>/gitpulse/lanes/claims.json` (projected as
/// [`ClaimSource::Declared`] with `run_id: Some("lane:<agent_id>")`).
pub fn read_unified(worktree: &Path, now_ms: u64) -> Result<StoreRead, String> {
    let mut store_read = read_for_worktree(worktree, now_ms)?;
    if store_read.untrusted {
        return Ok(store_read);
    }
    let repo_str = worktree.to_string_lossy();
    let live_lanes = crate::engine::agent_bus::list_live_lanes_at(repo_str.as_ref(), now_ms)
        .map_err(|err| err.into_message())?;
    for lane in live_lanes {
        let wt = lane
            .worktree_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| worktree.display().to_string());
        let run_id = Some(format!("lane:{}", lane.agent_id));
        for raw_path in &lane.claimed_files {
            let Ok(path) = normalize_rel(raw_path) else {
                continue;
            };
            store_read.rows.push(FileClaim {
                source: ClaimSource::Declared,
                session_id: lane.session_id.clone(),
                run_id: run_id.clone(),
                path,
                worktree: wt.clone(),
                ts_ms: lane.updated_at_ms,
                cwd: lane.worktree_path.clone(),
            });
        }
    }
    store_read.rows = deduplicate_inferred_claims(store_read.rows);
    store_read.rows.sort_by_key(|claim| claim.ts_ms);
    Ok(store_read)
}

/// Canonicalizes a worktree path string for deduplication comparisons.
fn normalized_worktree_key(worktree: &str) -> String {
    let trimmed = worktree.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let path = Path::new(trimmed);
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    resolved
        .to_string_lossy()
        .trim_end_matches(['/', '\\'])
        .to_string()
}

/// Deduplicates hook-observed (and live lane) claims against worktree-inferred
/// claims for the same `(worktree, path)`:
///
/// * If an active hook-observed claim (`ClaimSource::Observed`) or live lane
///   claim (`run_id` starting with `lane:`) already covers `(worktree, path)`,
///   any `inferred:*` claim for that same `(worktree, path)` is dropped so
///   peers see one clear holder notice without duplicates.
/// * If multiple `inferred:*` claims exist for the same `(worktree, path)`,
///   only the newest one is kept.
pub fn deduplicate_inferred_claims(rows: Vec<FileClaim>) -> Vec<FileClaim> {
    let mut covered_by_exact: std::collections::HashSet<(String, String)> =
        std::collections::HashSet::new();
    for claim in &rows {
        let is_exact = claim.source == ClaimSource::Observed
            || claim
                .run_id
                .as_deref()
                .is_some_and(|run| run.starts_with("lane:"));
        if is_exact {
            covered_by_exact.insert((normalized_worktree_key(&claim.worktree), claim.path.clone()));
        }
    }

    let mut newest_inferred: std::collections::HashMap<(String, String), (usize, u64)> =
        std::collections::HashMap::new();
    for (idx, claim) in rows.iter().enumerate() {
        if !is_inferred_claim(claim) {
            continue;
        }
        let key = (normalized_worktree_key(&claim.worktree), claim.path.clone());
        if covered_by_exact.contains(&key) {
            continue;
        }
        match newest_inferred.get(&key) {
            Some(&(_, prev_ts)) if prev_ts > claim.ts_ms => {}
            _ => {
                newest_inferred.insert(key, (idx, claim.ts_ms));
            }
        }
    }

    rows.into_iter()
        .enumerate()
        .filter(|(idx, claim)| {
            if !is_inferred_claim(claim) {
                return true;
            }
            let key = (normalized_worktree_key(&claim.worktree), claim.path.clone());
            !covered_by_exact.contains(&key)
                && newest_inferred
                    .get(&key)
                    .is_some_and(|&(best_idx, _)| best_idx == *idx)
        })
        .map(|(_, claim)| claim)
        .collect()
}

/// Appends deduplicated passive-observer claims for `paths` in `worktree`
/// under `run_id` (must start with [`INFERRED_RUN_PREFIX`]).
///
/// Untrusted repositories record nothing. Any path already covered by an
/// active hook-observed claim (or identical inferred claim) in the same
/// worktree is skipped so hook-capable hosts never receive duplicate observer
/// writes. Returns the number of newly appended inferred claims.
pub fn record_inferred_claims(
    worktree: &Path,
    run_id: &str,
    paths: &[String],
    now_ms: u64,
) -> Result<usize, String> {
    if paths.is_empty() || !admitted(worktree)? {
        return Ok(0);
    }
    if !run_id.starts_with(INFERRED_RUN_PREFIX) {
        return Err("an inferred claim run_id must start with 'inferred:'".into());
    }
    bounded(run_id, "an inferred claim run_id")?;

    let common = git_common(worktree)?;
    let store = store_path(&common);
    let existing = read_store(&store, now_ms, DEFAULT_TTL_MS, DEFAULT_CAP)?;
    let wt_str = worktree.display().to_string();
    let wt_key = normalized_worktree_key(&wt_str);

    let mut covered: std::collections::HashSet<String> = std::collections::HashSet::new();
    for claim in &existing.rows {
        if normalized_worktree_key(&claim.worktree) != wt_key {
            continue;
        }
        let exact_hook = claim.source == ClaimSource::Observed;
        let same_inferred = is_inferred_claim(claim) && claim.run_id.as_deref() == Some(run_id);
        if exact_hook || same_inferred {
            covered.insert(claim.path.clone());
        }
    }

    let mut batch = Vec::new();
    let mut seen_batch = std::collections::HashSet::new();
    for raw in paths {
        let rel = normalize_rel(raw)?;
        if covered.contains(&rel) || !seen_batch.insert(rel.clone()) {
            continue;
        }
        batch.push(FileClaim {
            source: ClaimSource::Declared,
            session_id: None,
            run_id: Some(run_id.to_string()),
            path: rel,
            worktree: wt_str.clone(),
            ts_ms: now_ms,
            cwd: Some(wt_str.clone()),
        });
    }
    if batch.is_empty() {
        return Ok(0);
    }
    append_claims_with(
        &store,
        &batch,
        DEFAULT_CAP,
        DEFAULT_TTL_MS,
        now_ms,
        existing.degraded().is_some(),
    )?;
    Ok(batch.len())
}

/// Reads the store without taking a lock, and without writing anything. A torn
/// or foreign line is skipped and counted; it never fails the read. The tools
/// that call this are advertised read-only, so a degraded store is reported
/// and left as it is: the next claim write repairs it.
pub fn read_store(store: &Path, now_ms: u64, ttl_ms: u64, cap: usize) -> Result<StoreRead, String> {
    let loaded = load_lines(store)?;
    let (rows, dropped) = trim_with_releases(loaded.rows, &loaded.releases, now_ms, ttl_ms, cap);
    // What an earlier compaction had to drop still counts until it is old.
    let evicted = live_evictions(&loaded.evicted, now_ms, ttl_ms);
    Ok(StoreRead {
        rows,
        skipped: loaded.skipped,
        future_rows: loaded.future_rows.len(),
        dropped: dropped + evicted.1,
        untrusted: false,
    })
}

/// Append one observed claim for an edit the hook is letting through. An
/// untrusted repository records nothing.
pub fn record_observed(
    worktree: &Path,
    session_id: &str,
    path: &str,
    cwd: &str,
    now_ms: u64,
) -> Result<(), String> {
    record_observed_with(worktree, session_id, path, cwd, now_ms, false)
}

/// [`record_observed`] for a caller that has just read the store and found it
/// degraded (`repair`): this write then tries to rewrite the store without its
/// bad lines. Reads never do; the repair belongs to a write.
pub fn record_observed_with(
    worktree: &Path,
    session_id: &str,
    path: &str,
    cwd: &str,
    now_ms: u64,
    repair: bool,
) -> Result<(), String> {
    if !admitted(worktree)? {
        return Ok(());
    }
    let common = git_common(worktree)?;
    let claim = FileClaim {
        source: ClaimSource::Observed,
        session_id: Some(session_id.to_string()),
        run_id: None,
        path: normalize_rel(path)?,
        worktree: worktree.display().to_string(),
        ts_ms: now_ms,
        cwd: Some(cwd.to_string()),
    };
    append_claims_with(
        &store_path(&common),
        std::slice::from_ref(&claim),
        DEFAULT_CAP,
        DEFAULT_TTL_MS,
        now_ms,
        repair,
    )
}

/// Declared claims for the paths a run said it would edit, in one locked
/// append. An empty list writes nothing. A run starts rarely, so this write
/// checks the store first and repairs it if it is degraded.
pub fn declare(
    git_common_dir: &Path,
    run_id: &str,
    worktree: &str,
    paths: &[String],
    now_ms: u64,
) -> Result<usize, String> {
    if run_id.is_empty() || paths.is_empty() {
        return Ok(0);
    }
    let mut batch = Vec::with_capacity(paths.len());
    for path in paths {
        batch.push(FileClaim {
            source: ClaimSource::Declared,
            session_id: None,
            run_id: Some(run_id.to_string()),
            path: normalize_rel(path)?,
            worktree: worktree.to_string(),
            ts_ms: now_ms,
            cwd: None,
        });
    }
    append_claims_with(
        &store_path(git_common_dir),
        &batch,
        DEFAULT_CAP,
        DEFAULT_TTL_MS,
        now_ms,
        true,
    )?;
    Ok(paths.len())
}

/// Revokes active `Observed`/`Declared` claims in `file-claims.jsonl` for
/// `holders` on `files` without acquiring `.bus.lock`.
pub fn release_file_claims(
    repo_path: &Path,
    holders: &[&str],
    files: &[String],
    now_ms: u64,
) -> Result<usize, String> {
    if holders.is_empty() || files.is_empty() || !admitted(repo_path)? {
        return Ok(0);
    }
    let common = git_common(repo_path)?;
    let mut clean_holders = Vec::new();
    for holder in holders {
        let trimmed = holder.trim();
        if trimmed.is_empty() {
            continue;
        }
        bounded(trimmed, "a claim holder")?;
        if !clean_holders.iter().any(|h| h == trimmed) {
            clean_holders.push(trimmed.to_string());
        }
    }
    if clean_holders.is_empty() {
        return Ok(0);
    }
    let mut normalized_files = Vec::new();
    for file in files {
        let rel = normalize_rel(file)?;
        if !normalized_files.contains(&rel) {
            normalized_files.push(rel);
        }
    }
    if normalized_files.is_empty() {
        return Ok(0);
    }
    let mut releases = Vec::with_capacity(clean_holders.len() * normalized_files.len());
    for holder in &clean_holders {
        for path in &normalized_files {
            releases.push(ReleasedMarker {
                released: true,
                holder: holder.clone(),
                path: path.clone(),
                ts_ms: now_ms,
            });
        }
    }
    append_entries_with(
        &store_path(&common),
        &[],
        &releases,
        DEFAULT_CAP,
        DEFAULT_TTL_MS,
        now_ms,
        true,
    )?;
    Ok(normalized_files.len())
}

/// Transfers `files` in `file-claims.jsonl` from `from_session_or_run` to
/// `to_session_or_run` at `to_worktree` in a single non-nested lock operation:
/// appends revocation tombstones for `from_session_or_run`'s 30m
/// `Observed`/`Declared` claims and records `to_session_or_run`'s `Declared`
/// claim.
pub fn transfer_file_claims(
    repo_path: &Path,
    from_session_or_run: &str,
    to_session_or_run: &str,
    to_worktree: &Path,
    files: &[String],
) -> Result<usize, String> {
    let from_clean = from_session_or_run.trim();
    if from_clean.is_empty() {
        return Err("from_session_or_run must not be empty".into());
    }
    let mut from_holders = vec![from_clean.to_string()];
    if let Some((_, suffix)) = from_clean.split_once(':') {
        if crate::workbench::terminal_command::is_canonical_uuid(suffix) {
            from_holders.push(suffix.to_ascii_lowercase());
        }
    }
    let to_clean = to_session_or_run.trim();
    let inferred_to_sid = if crate::workbench::terminal_command::is_canonical_uuid(to_clean) {
        Some(to_clean.to_ascii_lowercase())
    } else {
        to_clean
            .split_once(':')
            .map(|(_, suffix)| suffix)
            .filter(|s| crate::workbench::terminal_command::is_canonical_uuid(s))
            .map(|s| s.to_ascii_lowercase())
    };
    transfer_file_claims_with_holders(
        repo_path,
        &from_holders,
        to_clean,
        inferred_to_sid.as_deref(),
        to_worktree,
        files,
        now_ms(),
    )
}

pub(crate) fn transfer_file_claims_with_holders(
    repo_path: &Path,
    from_holders: &[String],
    to_run_or_peer: &str,
    to_session_id: Option<&str>,
    to_worktree: &Path,
    files: &[String],
    now_ms: u64,
) -> Result<usize, String> {
    let to_clean = to_run_or_peer.trim();
    if to_clean.is_empty() {
        return Err("to_session_or_run must not be empty".into());
    }
    bounded(to_clean, "a claim target holder")?;
    let to_wt_str = to_worktree.display().to_string();
    bounded(&to_wt_str, "a claim worktree")?;
    if files.is_empty() || !admitted(repo_path)? {
        return Ok(0);
    }
    let common = git_common(repo_path)?;
    let mut normalized_files = Vec::new();
    for file in files {
        let rel = normalize_rel(file)?;
        if !normalized_files.contains(&rel) {
            normalized_files.push(rel);
        }
    }
    if normalized_files.is_empty() {
        return Ok(0);
    }

    let to_sid_clean = to_session_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(ref sid) = to_sid_clean {
        bounded(sid, "a claim session_id")?;
    }

    let mut releases = Vec::new();
    let mut seen_holders = std::collections::HashSet::new();
    for raw in from_holders {
        let holder = raw.trim();
        if holder.is_empty() || holder == to_clean || to_sid_clean.as_deref() == Some(holder) {
            continue;
        }
        bounded(holder, "a claim holder")?;
        if seen_holders.insert(holder.to_string()) {
            for path in &normalized_files {
                releases.push(ReleasedMarker {
                    released: true,
                    holder: holder.to_string(),
                    path: path.clone(),
                    ts_ms: now_ms,
                });
            }
        }
    }

    let mut new_claims = Vec::with_capacity(normalized_files.len());
    for path in &normalized_files {
        new_claims.push(FileClaim {
            source: ClaimSource::Declared,
            session_id: to_sid_clean.clone(),
            run_id: Some(to_clean.to_string()),
            path: path.clone(),
            worktree: to_wt_str.clone(),
            ts_ms: now_ms,
            cwd: Some(to_wt_str.clone()),
        });
    }

    append_entries_with(
        &store_path(&common),
        &new_claims,
        &releases,
        DEFAULT_CAP,
        DEFAULT_TTL_MS,
        now_ms,
        true,
    )?;
    Ok(normalized_files.len())
}

pub fn append_claim(
    store: &Path,
    claim: &FileClaim,
    cap: usize,
    ttl_ms: u64,
    now_ms: u64,
) -> Result<(), String> {
    append_claims(store, std::slice::from_ref(claim), cap, ttl_ms, now_ms)
}

/// Appends every claim in `claims` under one lock acquisition.
pub fn append_claims(
    store: &Path,
    claims: &[FileClaim],
    cap: usize,
    ttl_ms: u64,
    now_ms: u64,
) -> Result<(), String> {
    append_claims_with(store, claims, cap, ttl_ms, now_ms, false)
}

/// [`append_claims`] that first reads the store, and rewrites it without its
/// bad lines when it finds any. That read costs a parse of the whole file, so
/// a hook that has just read the store passes the result of that read instead
/// of paying for a second one on every edit.
pub fn append_claims_repairing(
    store: &Path,
    claims: &[FileClaim],
    cap: usize,
    ttl_ms: u64,
    now_ms: u64,
) -> Result<(), String> {
    append_claims_with(store, claims, cap, ttl_ms, now_ms, true)
}

fn append_claims_with(
    store: &Path,
    claims: &[FileClaim],
    cap: usize,
    ttl_ms: u64,
    now_ms: u64,
    repair: bool,
) -> Result<(), String> {
    append_entries_with(store, claims, &[], cap, ttl_ms, now_ms, repair)
}

fn append_entries_with(
    store: &Path,
    claims: &[FileClaim],
    releases: &[ReleasedMarker],
    cap: usize,
    ttl_ms: u64,
    now_ms: u64,
    repair: bool,
) -> Result<(), String> {
    if claims.is_empty() && releases.is_empty() {
        return Ok(());
    }
    let cap = cap.max(1);
    let mut buffer = String::new();
    for release in releases {
        normalize_rel(&release.path)?;
        bounded(&release.holder, "a claim holder")?;
        let line = serde_json::to_string(release).map_err(|error| error.to_string())?;
        if line.len() > MAX_LINE_BYTES {
            return Err("a claim release exceeds its size limit".into());
        }
        buffer.push_str(&line);
        buffer.push('\n');
    }
    for claim in claims {
        validate(claim)?;
        let line = serialize_claim_line(claim)?;
        if line.len() > MAX_LINE_BYTES {
            return Err("a claim exceeds its size limit".into());
        }
        buffer.push_str(&line);
        buffer.push('\n');
    }
    let len = fs::metadata(store).map(|meta| meta.len()).unwrap_or(0);
    let (threshold, _) = compaction_limits(cap);
    // A degraded store, when the caller asked for the check, is compacted by
    // this write however small the file is.
    let degraded = if repair {
        load_lines(store).ok().filter(|loaded| loaded.skipped > 0)
    } else {
        None
    };
    if degraded.is_none() && len < threshold && len < MAX_STORE_BYTES {
        // Nearly every append finds the file ending in a newline and goes
        // straight to the shared lock, so appends never queue behind each
        // other. A file that does not end in one is a dead writer's fragment or
        // a row another process is writing right now, and a writer among
        // writers cannot tell which. It only tries a repair first: a compaction
        // that takes the exclusive lock without waiting, and under it, with no
        // append in flight, drops whatever follows the last newline. Then the
        // row is appended under the shared lock, whatever the repair found. If
        // the lock was not free, the row shares a line with the fragment: the
        // reader counts that one line, and the next repair removes it.
        if ends_mid_line(store) {
            heal(store, cap, ttl_ms, now_ms);
        }
        return with_lock(store, Mode::Shared, wait(), || append_plain(store, &buffer));
    }
    // Reading, parsing, trimming and rendering is most of a compaction, so it
    // is done before the exclusive lock is asked for. Appends made meanwhile
    // are the bytes past `prepared.end`; they are copied onto the new file under
    // the lock, which is then held only for a read of that tail, one write and
    // a rename. When several hooks cross the threshold together, the first to
    // get the lock compacts and the rest find a store that is already small:
    // they append to it instead of compacting again, so none of them holds the
    // lock for a second rewrite.
    let repairing = degraded.is_some();
    let mut prepared = match degraded {
        Some(loaded) => {
            prepare_from_loaded_with_releases(store, loaded, claims, releases, cap, ttl_ms, now_ms)?
        }
        None => prepare_compaction_with_releases(store, claims, releases, cap, ttl_ms, now_ms)?,
    };
    // A repair never waits for the lock: a store that stays degraded costs the
    // next writer a try, not this one a delay. A size compaction waits the same
    // 20 ms every claim operation gets.
    let lock_wait = if repairing { Duration::ZERO } else { wait() };
    prepared.catch_up(store);
    let attempt = with_lock_if_free(store, Mode::Exclusive, lock_wait, || {
        compact_locked(store, &mut prepared, &buffer, repairing, threshold)
    })?;
    if attempt.is_some() {
        return Ok(());
    }
    // Another hook is mid-append, so the exclusive lock was not free in time.
    // The claim is not lost for that: it is appended under the shared lock, and
    // the next writer compacts.
    with_lock(store, Mode::Shared, wait(), || append_plain(store, &buffer))
}

/// The lock wait every claim operation gets. One place, so it is not widened by
/// one caller.
fn wait() -> Duration {
    Duration::from_millis(LOCK_WAIT_MS)
}

/// The byte size that starts a compaction for `cap`, and how many bytes a
/// compaction may leave: three quarters of that, so the next one is thousands
/// of appends away rather than the very next append.
fn compaction_limits(cap: usize) -> (u64, u64) {
    let threshold = (cap.max(1) as u64).saturating_mul(COMPACT_BYTES_PER_ROW);
    (threshold, threshold / 4 * 3)
}

/// A compaction's new file, already written, and which bytes of the old one it
/// was made from. The file is removed unless a compaction renames it into place.
struct Prepared {
    /// Where the read it was made from stopped; the bytes after it are appends.
    end: u64,
    /// The file that was read, when the platform can say which.
    id: Option<(u64, u64)>,
    /// The handle that read it, held open until the compaction is done. `id` is
    /// a device and inode number, and a number is reused: once another writer
    /// renames its compaction over the store, the file this was read from is
    /// unlinked, and a later compaction's new file can be given the same
    /// number and be renamed over the store in turn. That file then passed for
    /// this one, and the rename here put back rows read long before, losing
    /// every append made to the file in between. An open handle keeps the
    /// inode, so its number cannot be given to another file while this holds it.
    _read: Option<fs::File>,
    /// The new file, beside the store.
    tmp: PathBuf,
    committed: bool,
}

impl Drop for Prepared {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.tmp);
        }
    }
}

impl Prepared {
    /// Copies the complete lines appended since this was read onto its file,
    /// without a lock, so what is left to copy under the exclusive lock is a
    /// few rows and not everything every other hook wrote while the parse and
    /// the write took their time. It stops when a read finds the store is no
    /// longer the file this was made from; the check under the lock decides.
    fn catch_up(&mut self, store: &Path) {
        for _ in 0..4 {
            let Some(mut tail) = read_tail_of(store, self.end, self.id) else {
                return;
            };
            let complete = tail
                .iter()
                .rposition(|byte| *byte == b'\n')
                .map_or(0, |at| at + 1);
            tail.truncate(complete);
            if tail.is_empty() {
                return;
            }
            let copied = OpenOptions::new()
                .append(true)
                .open(&self.tmp)
                .and_then(|mut file| file.write_all(&tail));
            if copied.is_err() {
                return;
            }
            self.end += complete as u64;
            if complete < 16 * 1024 {
                return;
            }
        }
    }

    /// Writes `text` to a file of its own beside `store`. The name carries this
    /// process and a counter, so hooks compacting together never share one.
    fn write(
        store: &Path,
        end: u64,
        id: Option<(u64, u64)>,
        read: Option<fs::File>,
        text: &str,
    ) -> Result<Self, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let tmp = store.with_extension(format!(
            "jsonl.{}.{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        if let Some(parent) = store.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        let prepared = Prepared {
            end,
            id,
            _read: read,
            tmp,
            committed: false,
        };
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&prepared.tmp)
            .map_err(|error| format!("cannot open claims {}: {error}", prepared.tmp.display()))?;
        file.write_all(text.as_bytes())
            .map_err(|error| format!("cannot write claims {}: {error}", prepared.tmp.display()))?;
        Ok(prepared)
    }
}

/// The compacted store as it would be written now: every live row up to the
/// cap, and no more bytes than [`compaction_limits`] allows. Expiry drops rows
/// first. Past the cap or the byte limit the oldest go, and that is logged.
fn prepare_compaction(
    store: &Path,
    claims: &[FileClaim],
    cap: usize,
    ttl_ms: u64,
    now_ms: u64,
) -> Result<Prepared, String> {
    prepare_compaction_with_releases(store, claims, &[], cap, ttl_ms, now_ms)
}

fn prepare_compaction_with_releases(
    store: &Path,
    claims: &[FileClaim],
    releases: &[ReleasedMarker],
    cap: usize,
    ttl_ms: u64,
    now_ms: u64,
) -> Result<Prepared, String> {
    prepare_from_loaded_with_releases(
        store,
        load_lines(store)?,
        claims,
        releases,
        cap,
        ttl_ms,
        now_ms,
    )
}

fn prepare_from_loaded_with_releases(
    store: &Path,
    loaded: Loaded,
    claims: &[FileClaim],
    releases: &[ReleasedMarker],
    cap: usize,
    ttl_ms: u64,
    now_ms: u64,
) -> Result<Prepared, String> {
    let mut rows = loaded.rows;
    rows.extend(claims.iter().cloned());
    let mut all_releases = loaded.releases;
    all_releases.extend(releases.iter().cloned());
    let (kept, mut dropped) = trim_with_releases(rows, &all_releases, now_ms, ttl_ms, cap);
    let (_, keep_bytes) = compaction_limits(cap);
    let mut release_text = String::new();
    let live_releases = dedupe_live_releases(&all_releases, now_ms, ttl_ms, cap);
    for rel in &live_releases {
        let line = serde_json::to_string(rel).map_err(|error| error.to_string())?;
        if (release_text.len() + line.len() + 1) as u64 <= keep_bytes / 4 {
            release_text.push_str(&line);
            release_text.push('\n');
        }
    }
    let mut future_text = String::new();
    let mut dropped_future = 0usize;
    for raw in &loaded.future_rows {
        if (future_text.len() + raw.len() + 1) as u64 <= keep_bytes / 4 {
            future_text.push_str(raw);
            future_text.push('\n');
        } else {
            dropped_future += 1;
        }
    }
    if dropped_future > 0 {
        dropped += dropped_future;
        log::warn!(
            target: "insights",
            "the claim store {} dropped {dropped_future} newer-schema claim line(s) that exceeded its compaction byte cap",
            store.display()
        );
    }
    let remaining_bytes = keep_bytes
        .saturating_sub(release_text.len() as u64)
        .saturating_sub(future_text.len() as u64);
    let (rows_text, over_bytes) = render(&kept, remaining_bytes)?;
    dropped += over_bytes;
    if dropped > 0 {
        log::warn!(
            target: "insights",
            "the claim store {} dropped {dropped} live claim(s) it could not keep within its cap",
            store.display()
        );
    }
    // The drop is written down, so the next read counts it. Earlier drops that
    // are still inside the TTL are carried into the same line.
    let (latest, carried) = live_evictions(&loaded.evicted, now_ms, ttl_ms);
    let total = carried + dropped;
    let mut text = String::new();
    if total > 0 {
        let marker = EvictedMarker {
            evicted: total,
            ts_ms: if dropped > 0 { now_ms } else { latest },
        };
        text.push_str(&serde_json::to_string(&marker).map_err(|error| error.to_string())?);
        text.push('\n');
    }
    text.push_str(&release_text);
    text.push_str(&future_text);
    text.push_str(&rows_text);
    Prepared::write(store, loaded.end, loaded.id, loaded.read, &text)
}

/// `kept` (oldest first) as store text, with the oldest rows left out until it
/// fits `max_bytes`. Returns the text and how many rows that cost.
fn render(kept: &[FileClaim], max_bytes: u64) -> Result<(String, usize), String> {
    let mut lines = Vec::with_capacity(kept.len());
    let mut bytes = 0u64;
    for row in kept {
        let line = serialize_claim_line(row)?;
        bytes += line.len() as u64 + 1;
        lines.push(line);
    }
    let mut skip = 0usize;
    while bytes > max_bytes && skip < lines.len() {
        bytes -= lines[skip].len() as u64 + 1;
        skip += 1;
    }
    let mut text = String::with_capacity(bytes as usize);
    for line in &lines[skip..] {
        text.push_str(line);
        text.push('\n');
    }
    Ok((text, skip))
}

/// Under the exclusive lock: puts whatever was appended since `prepared` was
/// read onto its file and renames it over the store. That is a read of a short
/// tail, one small write and a rename; the rest was done before the lock was
/// asked for. A store that is no longer the file that was read (someone else
/// compacted) is left alone and `buffer`, if any, is appended to it; so is a
/// store that has fallen under `threshold` unless `force`. Returns whether the
/// store was rewritten.
fn compact_locked(
    store: &Path,
    prepared: &mut Prepared,
    buffer: &str,
    force: bool,
    threshold: u64,
) -> Result<bool, String> {
    let len = fs::metadata(store).map(|meta| meta.len()).unwrap_or(0);
    // The file at the path now has to be the very file the prepared rows were
    // read from, by the identity of the handle that read them. If it is not,
    // another writer compacted or repaired in between and the rows and offsets
    // here describe a file that no longer exists: nothing is copied from this
    // preparation, and the claim is appended to what is there.
    let same_file = path_identity(store) == prepared.id && len >= prepared.end;
    if !same_file || (!force && len < threshold) {
        if !buffer.is_empty() {
            append_exclusive(store, buffer)?;
        }
        return Ok(false);
    }
    let mut tail = read_from(store, prepared.end)?;
    // No append is in flight under the exclusive lock, so whatever follows the
    // last newline is a dead writer's fragment, not a row being written. It is
    // left out of the new file, and the file is repaired.
    let complete = tail
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |at| at + 1);
    tail.truncate(complete);
    if !tail.is_empty() {
        OpenOptions::new()
            .append(true)
            .open(&prepared.tmp)
            .and_then(|mut file| file.write_all(&tail))
            .map_err(|error| format!("cannot write claims {}: {error}", prepared.tmp.display()))?;
    }
    fs::rename(&prepared.tmp, store).map_err(|error| {
        format!(
            "cannot replace claims {} with {}: {error}",
            store.display(),
            prepared.tmp.display()
        )
    })?;
    prepared.committed = true;
    Ok(true)
}

/// Rewrites the store without its bad lines, if the exclusive lock is free
/// right now. Never waits and never fails the caller: a store that stays
/// degraded is reported again by the next read.
fn heal(store: &Path, cap: usize, ttl_ms: u64, now_ms: u64) {
    if let Ok(prepared) = prepare_compaction(store, &[], cap, ttl_ms, now_ms) {
        try_repair(store, prepared, cap);
    }
}

fn try_repair(store: &Path, mut prepared: Prepared, cap: usize) -> bool {
    let (threshold, _) = compaction_limits(cap);
    prepared.catch_up(store);
    matches!(
        with_lock_if_free(store, Mode::Exclusive, Duration::ZERO, || {
            compact_locked(store, &mut prepared, "", true, threshold)
        }),
        Ok(Some(true))
    )
}

/// The bytes from `offset` on of the file `expected` names, read through one
/// handle that is checked to be that file. `None` when the store is another
/// file now, is shorter than `offset`, or cannot be read.
fn read_tail_of(store: &Path, offset: u64, expected: Option<(u64, u64)>) -> Option<Vec<u8>> {
    let mut file = fs::File::open(store).ok()?;
    let meta = file.metadata().ok()?;
    if handle_identity(&meta) != expected || meta.len() < offset {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut tail = Vec::new();
    file.take(MAX_STORE_BYTES).read_to_end(&mut tail).ok()?;
    Some(tail)
}

/// The bytes of the store from `offset` on: what was appended since a read
/// that stopped there.
fn read_from(store: &Path, offset: u64) -> Result<Vec<u8>, String> {
    let read_error =
        |error: std::io::Error| format!("cannot read claims {}: {error}", store.display());
    let mut file = fs::File::open(store).map_err(read_error)?;
    file.seek(SeekFrom::Start(offset)).map_err(read_error)?;
    let mut tail = Vec::new();
    file.take(MAX_STORE_BYTES)
        .read_to_end(&mut tail)
        .map_err(read_error)?;
    Ok(tail)
}

/// Which file `meta` describes, so a compaction can tell its read was of the
/// file it is about to replace. `None` where the platform cannot say.
fn handle_identity(meta: &fs::Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

/// Which file is at `path` now.
fn path_identity(path: &Path) -> Option<(u64, u64)> {
    fs::metadata(path)
        .ok()
        .and_then(|meta| handle_identity(&meta))
}

/// The newest time and the total count of evictions still inside the TTL.
fn live_evictions(markers: &[(u64, usize)], now_ms: u64, ttl_ms: u64) -> (u64, usize) {
    markers
        .iter()
        .filter(|(ts, _)| now_ms.saturating_sub(*ts) <= ttl_ms)
        .fold((0, 0), |(latest, total), (ts, count)| {
            (latest.max(*ts), total + count)
        })
}

fn holder_matches(claim: &FileClaim, holder: &str) -> bool {
    let eq_id = |candidate: &str| {
        candidate == holder
            || (crate::workbench::terminal_command::is_canonical_uuid(candidate)
                && candidate.eq_ignore_ascii_case(holder))
    };
    claim.session_id.as_deref().is_some_and(eq_id) || claim.run_id.as_deref().is_some_and(eq_id)
}

fn dedupe_live_releases(
    releases: &[ReleasedMarker],
    now_ms: u64,
    ttl_ms: u64,
    cap: usize,
) -> Vec<ReleasedMarker> {
    let mut by_key: std::collections::HashMap<(String, String), ReleasedMarker> =
        std::collections::HashMap::new();
    for rel in releases {
        if !rel.released || now_ms.saturating_sub(rel.ts_ms) > ttl_ms {
            continue;
        }
        let key = (rel.holder.clone(), rel.path.clone());
        match by_key.get_mut(&key) {
            Some(existing) if existing.ts_ms <= rel.ts_ms => *existing = rel.clone(),
            None => {
                by_key.insert(key, rel.clone());
            }
            _ => {}
        }
    }
    let mut out: Vec<ReleasedMarker> = by_key.into_values().collect();
    out.sort_by_key(|r| std::cmp::Reverse(r.ts_ms));
    out.truncate(cap);
    out.reverse();
    out
}

/// Live rows, oldest first: expired and released rows dropped, one row per
/// holder and path (the newest), then the newest `cap` kept. Also how many live
/// rows the cap cost, so a caller never presents a cut list as a whole one.
fn trim_with_releases(
    rows: Vec<FileClaim>,
    releases: &[ReleasedMarker],
    now_ms: u64,
    ttl_ms: u64,
    cap: usize,
) -> (Vec<FileClaim>, usize) {
    let live_releases: Vec<&ReleasedMarker> = releases
        .iter()
        .filter(|rel| rel.released && now_ms.saturating_sub(rel.ts_ms) <= ttl_ms)
        .collect();
    let mut indexed: Vec<(usize, FileClaim)> = rows
        .into_iter()
        .enumerate()
        .filter(|(_, claim)| {
            if now_ms.saturating_sub(claim.ts_ms) > ttl_ms {
                return false;
            }
            !live_releases.iter().any(|rel| {
                rel.path == claim.path
                    && rel.ts_ms >= claim.ts_ms
                    && holder_matches(claim, &rel.holder)
            })
        })
        .collect();
    indexed.sort_by_key(|(index, claim)| (claim.ts_ms, *index));
    let mut seen = std::collections::HashSet::new();
    let mut newest_first: Vec<FileClaim> = Vec::new();
    for (_, claim) in indexed.into_iter().rev() {
        let holder = match claim.source {
            ClaimSource::Observed => claim.session_id.clone(),
            ClaimSource::Declared => claim.run_id.clone(),
        };
        let key = (
            claim.source as u8,
            holder.unwrap_or_default(),
            claim.worktree.clone(),
            claim.path.clone(),
        );
        if seen.insert(key) {
            newest_first.push(claim);
        }
    }
    let dropped = newest_first.len().saturating_sub(cap);
    newest_first.truncate(cap);
    newest_first.reverse();
    (newest_first, dropped)
}

/// The nearest ancestor of `path` that exists, when it is not a directory.
/// Unix says "not a directory" for a store under a regular file; Windows says
/// "not found", which would read as a store never written. A path whose
/// nearest existing ancestor is a directory is simply missing.
fn file_in_the_way(path: &Path) -> Option<&Path> {
    path.ancestors()
        .skip(1)
        .find_map(|ancestor| match fs::metadata(ancestor) {
            Ok(meta) => Some((!meta.is_dir()).then_some(ancestor)),
            Err(_) => None,
        })
        .flatten()
}

/// Every parsable, terminated line of the store, and how many were skipped.
///
/// A store past [`MAX_STORE_BYTES`] is read from its tail; its cut head counts
/// as one skipped line.
fn load_lines(store: &Path) -> Result<Loaded, String> {
    let mut file = match fs::File::open(store) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if let Some(blocker) = file_in_the_way(store) {
                return Err(format!(
                    "cannot read claims {}: {} is not a directory",
                    store.display(),
                    blocker.display()
                ));
            }
            return Ok(Loaded::default());
        }
        Err(error) => {
            return Err(format!("cannot read claims {}: {error}", store.display()));
        }
    };
    let read_error =
        |error: std::io::Error| format!("cannot read claims {}: {error}", store.display());
    // Which file this is, and how long it is, from the handle that is read. Asking
    // the path afterwards would name whatever another writer renamed over the
    // store in between, with this file's rows and offsets.
    let meta = file.metadata().map_err(read_error)?;
    let id = handle_identity(&meta);
    let len = meta.len();
    let cut_head = len > MAX_STORE_BYTES;
    let start = if cut_head { len - MAX_STORE_BYTES } else { 0 };
    if cut_head {
        file.seek(SeekFrom::Start(start)).map_err(read_error)?;
    }
    let mut buf = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_STORE_BYTES)
        .read_to_end(&mut buf)
        .map_err(read_error)?;
    // The read stops at the last newline it saw. What follows it may be a row
    // another process is still writing, which this read cannot tell from a torn
    // one, so a compaction made from this read takes it from the file under the
    // exclusive lock instead.
    let complete = buf
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |at| at + 1);
    let parsed = parse_lines(&buf, cut_head);
    Ok(Loaded {
        rows: parsed.rows,
        releases: parsed.releases,
        evicted: parsed.evicted,
        future_rows: parsed.future_rows,
        skipped: parsed.skipped,
        end: start + complete as u64,
        id,
        // Only where `id` is an inode: elsewhere it is `None`, the handle pins
        // nothing, and Windows may refuse to rename over a file still open.
        read: cfg!(unix).then_some(file),
    })
}

/// What one read of the store found, and where its last complete line ended.
#[derive(Default)]
struct Loaded {
    rows: Vec<FileClaim>,
    releases: Vec<ReleasedMarker>,
    /// Evictions a compaction recorded: when, and how many live claims.
    evicted: Vec<(u64, usize)>,
    /// Valid JSON rows stamped with a newer schema version (`v > FILE_CLAIM_SCHEMA_VERSION`),
    /// preserved verbatim across compactions so an older build never deletes newer claims.
    future_rows: Vec<String>,
    skipped: usize,
    /// The byte offset just past the last newline the read saw.
    end: u64,
    /// The file that was read, from its own handle, when the platform can say.
    id: Option<(u64, u64)>,
    /// That handle, still open: a compaction made from this read keeps it so
    /// `id` cannot be reused by another file meanwhile (see [`Prepared`]).
    read: Option<fs::File>,
}

/// A line appended when a holder releases or transfers a file claim before TTL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ReleasedMarker {
    released: bool,
    holder: String,
    path: String,
    ts_ms: u64,
}

/// A line a compaction writes when it had to drop live claims, so the next read
/// counts them instead of the loss being a log line.
#[derive(Serialize, Deserialize)]
struct EvictedMarker {
    evicted: usize,
    ts_ms: u64,
}

struct Parsed {
    rows: Vec<FileClaim>,
    releases: Vec<ReleasedMarker>,
    evicted: Vec<(u64, usize)>,
    future_rows: Vec<String>,
    skipped: usize,
}

fn parse_lines(buf: &[u8], cut_head: bool) -> Parsed {
    let terminated = buf.last().is_none_or(|last| *last == b'\n');
    let segments: Vec<&[u8]> = buf.split(|byte| *byte == b'\n').collect();
    let last = segments.len().saturating_sub(1);
    let mut parsed = Parsed {
        rows: Vec::new(),
        releases: Vec::new(),
        evicted: Vec::new(),
        future_rows: Vec::new(),
        skipped: 0,
    };
    for (index, segment) in segments.into_iter().enumerate() {
        if segment.is_empty() {
            continue;
        }
        let torn_head = cut_head && index == 0;
        let unterminated = !terminated && index == last;
        if torn_head || unterminated || segment.len() > MAX_LINE_BYTES {
            parsed.skipped += 1;
            continue;
        }
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(segment) {
            if let Some(raw_v) = value.get("v") {
                match raw_v.as_u64() {
                    Some(v) if v > u64::from(FILE_CLAIM_SCHEMA_VERSION) => {
                        if let Ok(raw_line) = std::str::from_utf8(segment) {
                            parsed.future_rows.push(raw_line.to_owned());
                        } else {
                            parsed.skipped += 1;
                        }
                        continue;
                    }
                    Some(0) | None => {
                        parsed.skipped += 1;
                        continue;
                    }
                    Some(_) => {}
                }
            }
            if let Ok(claim) = serde_json::from_value::<FileClaim>(value.clone()) {
                parsed.rows.push(claim);
            } else if let Ok(rel) = serde_json::from_value::<ReleasedMarker>(value.clone()) {
                if rel.released {
                    parsed.releases.push(rel);
                } else {
                    parsed.skipped += 1;
                }
            } else if let Ok(marker) = serde_json::from_value::<EvictedMarker>(value) {
                parsed.evicted.push((marker.ts_ms, marker.evicted));
            } else {
                parsed.skipped += 1;
            }
        } else {
            parsed.skipped += 1;
        }
    }
    parsed
}

/// Whether the store's last byte is not a newline: a dead writer's fragment, or
/// a row another process is writing right now. Without a lock this cannot tell
/// which, so it is only ever a reason to try for the exclusive lock.
fn ends_mid_line(store: &Path) -> bool {
    let Ok(mut file) = fs::File::open(store) else {
        return false;
    };
    let Ok(len) = file.metadata().map(|meta| meta.len()) else {
        return false;
    };
    if len == 0 {
        return false;
    }
    let mut last = [0u8; 1];
    file.seek(SeekFrom::Start(len - 1)).is_ok()
        && file.read_exact(&mut last).is_ok()
        && last[0] != b'\n'
}

/// Appends `buffer` (whole rows, each ending in `\n`) in one write, under the
/// exclusive lock. No other writer is mid-append, so a last byte that is not a
/// newline is a writer that died: the buffer then starts with a newline so the
/// torn line stands alone. Returns whether it found one.
fn append_exclusive(store: &Path, buffer: &str) -> Result<bool, String> {
    let mut file = open_store(store)?;
    let append_error =
        |error: std::io::Error| format!("cannot append claim {}: {error}", store.display());
    let len = file.metadata().map_err(append_error)?.len();
    let mut torn = false;
    if len > 0 {
        let mut last = [0u8; 1];
        file.seek(SeekFrom::Start(len - 1)).map_err(append_error)?;
        file.read_exact(&mut last).map_err(append_error)?;
        torn = last[0] != b'\n';
    }
    let mut bytes = Vec::with_capacity(buffer.len() + 1);
    if torn {
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(buffer.as_bytes());
    file.write_all(&bytes).map_err(append_error)?;
    Ok(torn)
}

/// Appends `buffer` in one write under the shared lock, and touches nothing
/// else. Other appenders are writing at the same time, so what the file ends
/// with is not this call's to judge: a last byte that is not a newline may be a
/// row still being written. Each row is a complete line starting at the end of
/// the file. After a real crash the first row appended here shares a line with
/// the dead writer's fragment; the reader counts that one line, and the next
/// exclusive writer repairs it.
fn append_plain(store: &Path, buffer: &str) -> Result<(), String> {
    let mut file = open_store(store)?;
    file.write_all(buffer.as_bytes())
        .map_err(|error| format!("cannot append claim {}: {error}", store.display()))
}

/// The store, opened for append and created when missing.
fn open_store(store: &Path) -> Result<fs::File, String> {
    if let Some(parent) = store.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let mut options = OpenOptions::new();
    options.read(true).append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(store)
        .map_err(|error| format!("cannot open claims {}: {error}", store.display()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// An append. Many may hold it at once.
    Shared,
    /// A compaction. Waits for appends to finish, and they for it.
    Exclusive,
}

/// Runs `body` under the claim lock, waiting up to `wait` for it. A lock that
/// is not free in time is an error.
fn with_lock<T>(
    store: &Path,
    mode: Mode,
    wait: Duration,
    body: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    with_lock_if_free(store, mode, wait, body)?.ok_or_else(|| {
        format!(
            "timed out waiting for claim lock {}",
            store.with_extension("lock").display()
        )
    })
}

/// [`with_lock`] that says `None` when the lock was not free within `wait`
/// instead of failing, so a caller with something else it can do does it.
fn with_lock_if_free<T>(
    store: &Path,
    mode: Mode,
    wait: Duration,
    body: impl FnOnce() -> Result<T, String>,
) -> Result<Option<T>, String> {
    // The lock file orders processes. Compaction also takes this mutex so two
    // threads of one process do not both rewrite; appends do not, so they do
    // not queue behind each other. Where there is no file lock, the mutex is
    // the only ordering there is and every writer takes it.
    static LOCAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _local = if cfg!(not(unix)) || mode == Mode::Exclusive {
        let guard = if wait.is_zero() {
            match LOCAL.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            }
        } else {
            LOCAL
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        };
        Some(guard)
    } else {
        None
    };
    match acquire(store, mode, wait)? {
        Acquired::Busy => Ok(None),
        Acquired::Held(_lock) => body().map(Some),
    }
}

struct HeldLock {
    #[cfg(unix)]
    file: fs::File,
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            // SAFETY: `file` is an open descriptor this guard owns.
            unsafe {
                libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }
}

enum Acquired {
    /// The lock, or `None` where the platform has no file lock to hold.
    Held(Option<HeldLock>),
    /// Not free within the wait.
    #[cfg_attr(not(unix), allow(dead_code))]
    Busy,
}

fn acquire(store: &Path, mode: Mode, wait: Duration) -> Result<Acquired, String> {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let lock_path = store.with_extension("lock");
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(&lock_path)
            .map_err(|error| format!("cannot open claim lock {}: {error}", lock_path.display()))?;
        let operation = match mode {
            Mode::Shared => libc::LOCK_SH,
            Mode::Exclusive => libc::LOCK_EX,
        } | libc::LOCK_NB;
        let deadline = std::time::Instant::now() + wait;
        loop {
            // SAFETY: `file` is an open descriptor this frame owns.
            let rc = unsafe { libc::flock(file.as_raw_fd(), operation) };
            if rc == 0 {
                return Ok(Acquired::Held(Some(HeldLock { file })));
            }
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            if std::time::Instant::now() >= deadline {
                return Ok(Acquired::Busy);
            }
            std::thread::sleep(Duration::from_micros(200));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (store, mode, wait);
        Ok(Acquired::Held(None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(path: &str, ts: u64) -> FileClaim {
        FileClaim {
            source: ClaimSource::Observed,
            session_id: Some(format!("session-{path}")),
            run_id: None,
            path: path.to_string(),
            worktree: "/worktree".into(),
            ts_ms: ts,
            cwd: Some("/worktree".into()),
        }
    }

    fn on_disk_paths(store: &Path) -> Vec<String> {
        fs::read_to_string(store)
            .unwrap()
            .lines()
            .filter(|line| !line.is_empty())
            // A compaction that dropped live claims leaves a count line.
            .filter_map(|line| serde_json::from_str::<FileClaim>(line).ok())
            .map(|claim| claim.path)
            .collect()
    }

    /// A store under a regular file cannot be read, and says so, on every
    /// platform; one under a directory that is merely absent is just empty.
    /// Windows reports the first as "not found", which read as an empty store.
    #[test]
    fn a_store_under_a_file_is_an_error_and_one_under_nothing_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("gitpulse"), b"x").unwrap();
        let under_a_file = dir.path().join("gitpulse").join("claims.jsonl");
        let error = load_lines(&under_a_file)
            .err()
            .expect("an error, not empty");
        assert!(error.to_lowercase().contains("not a directory"), "{error}");

        let under_nothing = dir
            .path()
            .join("absent")
            .join("deeper")
            .join("claims.jsonl");
        assert!(load_lines(&under_nothing).is_ok());
        let in_a_directory = dir.path().join("claims.jsonl");
        assert!(load_lines(&in_a_directory).is_ok());
    }

    #[test]
    fn the_store_drops_expired_rows_without_sleeping_and_evicts_the_oldest_past_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("file-claims.jsonl");
        let ttl = 1_000;
        let cap = 2;
        // Enough rows to cross the compaction threshold (cap * 512 bytes), so
        // the file itself is rewritten. A read-side trim alone would hide an
        // append path that never evicted.
        for index in 0..12u64 {
            let name = format!("{index:02}.rs");
            append_claim(
                &store,
                &claim(&name, 1_000 + index),
                cap,
                ttl,
                1_000 + index,
            )
            .unwrap();
        }
        let live = read_store(&store, 1_100, ttl, cap).unwrap();
        let paths: Vec<_> = live.rows.iter().map(|row| row.path.as_str()).collect();
        assert!(
            paths.len() <= cap && !paths.contains(&"00.rs") && paths.contains(&"11.rs"),
            "{paths:?}"
        );
        let on_disk = on_disk_paths(&store);
        assert!(
            on_disk.len() < 12 && !on_disk.iter().any(|path| path == "00.rs"),
            "the file was never rewritten: on disk {on_disk:?}"
        );
        assert!(on_disk.iter().any(|path| path == "11.rs"), "{on_disk:?}");
        let expired = read_store(&store, 1_011 + ttl + 1, ttl, cap).unwrap();
        assert!(expired.rows.is_empty(), "{expired:?}");
    }

    #[test]
    fn a_missing_store_is_empty_and_an_unwritable_store_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope").join("file-claims.jsonl");
        let read = read_store(&missing, 1, DEFAULT_TTL_MS, 4).unwrap();
        assert!(read.rows.is_empty() && read.skipped == 0, "{read:?}");
        let blocker = dir.path().join("not-a-directory");
        fs::write(&blocker, b"x").unwrap();
        let store = blocker.join("file-claims.jsonl");
        let error = append_claim(&store, &claim("a.rs", 1), 4, DEFAULT_TTL_MS, 1).unwrap_err();
        assert!(!error.is_empty(), "{error}");
    }

    #[test]
    fn one_append_on_an_empty_store_stays_well_under_the_hook_budget() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("gitpulse").join("file-claims.jsonl");
        let started = std::time::Instant::now();
        append_claim(&store, &claim("a.rs", 1), DEFAULT_CAP, DEFAULT_TTL_MS, 1).unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed.as_millis() < 50,
            "append took {elapsed:?}; the hook budget is 8s and the target is under 1ms"
        );
    }

    /// C1. A row is one buffer ending in a newline: the previous implementation
    /// wrote the row and its newline separately, so a writer killed between
    /// them left a line with no terminator.
    #[test]
    fn a_row_is_written_whole_and_ends_in_a_newline() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("file-claims.jsonl");
        append_claim(&store, &claim("a.rs", 1), 8, DEFAULT_TTL_MS, 1).unwrap();
        append_claim(&store, &claim("b.rs", 2), 8, DEFAULT_TTL_MS, 2).unwrap();
        let text = fs::read_to_string(&store).unwrap();
        assert!(
            text.ends_with('\n') && text.lines().count() == 2,
            "{text:?}"
        );
    }

    /// C1. One torn line used to fail every later read and every compacting
    /// append for good, because only a successful rewrite could remove it and
    /// the rewrite refused to read the store. Here another hook holds the lock
    /// the repair needs, so the torn line stays and is counted: skipped and
    /// reported, never a failure, and repaired by the first read that can.
    #[cfg(unix)]
    #[test]
    fn a_torn_line_is_skipped_and_counted_and_every_good_row_survives_the_appends_after_it() {
        use std::os::unix::io::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("gitpulse").join("file-claims.jsonl");
        let now = 1_000_000u64;
        append_claim(
            &store,
            &claim("a.rs", now),
            DEFAULT_CAP,
            DEFAULT_TTL_MS,
            now,
        )
        .unwrap();
        // Another hook is mid-append: it holds the shared lock, which keeps the
        // exclusive lock a repair needs from being free.
        let holder = OpenOptions::new()
            .read(true)
            .write(true)
            .open(store.with_extension("lock"))
            .unwrap();
        // SAFETY: `holder` is an open descriptor owned by this test.
        assert_eq!(unsafe { libc::flock(holder.as_raw_fd(), libc::LOCK_SH) }, 0);
        // A writer cut off mid-row: no newline, and not JSON.
        let torn = serde_json::to_string(&claim("torn.rs", now)).unwrap();
        let mut file = OpenOptions::new().append(true).open(&store).unwrap();
        file.write_all(&torn.as_bytes()[..torn.len() / 2]).unwrap();
        drop(file);
        append_claim(
            &store,
            &claim("b.rs", now + 1),
            DEFAULT_CAP,
            DEFAULT_TTL_MS,
            now + 1,
        )
        .unwrap();
        append_claim(
            &store,
            &claim("c.rs", now + 2),
            DEFAULT_CAP,
            DEFAULT_TTL_MS,
            now + 2,
        )
        .unwrap();

        let read = read_store(&store, now + 3, DEFAULT_TTL_MS, DEFAULT_CAP).unwrap();
        let paths: Vec<_> = read.rows.iter().map(|row| row.path.as_str()).collect();
        // b.rs was appended while the lock was shared, straight after the dead
        // writer's fragment, so it shares that one line: the fragment and the row
        // after it are what a crash costs, and the reader counts the line.
        assert_eq!(paths, ["a.rs", "c.rs"], "{read:?}");
        assert_eq!(read.skipped, 1, "the torn line is counted, not hidden");
        assert!(
            read.degraded()
                .is_some_and(|text| text.contains("1 unreadable")),
            "{read:?}"
        );
        // The lock comes free. A read still only reports: the file does not
        // change. The next write that can repair does, and the read after it is
        // clean.
        // SAFETY: as above.
        unsafe { libc::flock(holder.as_raw_fd(), libc::LOCK_UN) };
        let before = fs::read(&store).unwrap();
        let again = read_store(&store, now + 3, DEFAULT_TTL_MS, DEFAULT_CAP).unwrap();
        assert_eq!(again.skipped, 1, "{again:?}");
        assert_eq!(fs::read(&store).unwrap(), before, "a read wrote the store");
        append_claims_repairing(
            &store,
            &[claim("d.rs", now + 3)],
            DEFAULT_CAP,
            DEFAULT_TTL_MS,
            now + 3,
        )
        .unwrap();
        let clean = read_store(&store, now + 3, DEFAULT_TTL_MS, DEFAULT_CAP).unwrap();
        assert_eq!((clean.rows.len(), clean.skipped), (3, 0), "{clean:?}");
        // Long after every claim expired the store still reads, and does not
        // fail the way the whole-store error did.
        let later = read_store(
            &store,
            now + DEFAULT_TTL_MS * 10,
            DEFAULT_TTL_MS,
            DEFAULT_CAP,
        );
        assert!(later.is_ok(), "{later:?}");
    }

    /// The cap is not silent: live claims past it are counted on the read, so a
    /// list cut at the cap never reads as the whole list.
    #[test]
    fn live_claims_past_the_cap_are_counted_not_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("file-claims.jsonl");
        let lines: String = (0..5u64)
            .map(|i| {
                format!(
                    "{}\n",
                    serde_json::to_string(&claim(&format!("{i}.rs"), 100 + i)).unwrap()
                )
            })
            .collect();
        fs::write(&store, lines).unwrap();
        let read = read_store(&store, 200, DEFAULT_TTL_MS, 2).unwrap();
        assert_eq!((read.rows.len(), read.dropped), (2, 3), "{read:?}");
        assert!(
            read.degraded()
                .is_some_and(|text| text.contains("3 older live claims past the store cap")),
            "{read:?}"
        );
        let whole = read_store(&store, 200, DEFAULT_TTL_MS, 8).unwrap();
        assert!(whole.degraded().is_none(), "{whole:?}");
    }

    /// C1. A torn tail is closed by the next append instead of swallowing it,
    /// and a final line with no newline is never trusted even if it parses.
    #[test]
    fn an_unterminated_final_line_is_skipped_even_when_it_parses() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("file-claims.jsonl");
        let whole = serde_json::to_string(&claim("a.rs", 5)).unwrap();
        fs::write(&store, whole).unwrap();
        let read = read_store(&store, 6, DEFAULT_TTL_MS, 8).unwrap();
        assert!(read.rows.is_empty() && read.skipped == 1, "{read:?}");
    }

    /// C1. The next compaction drops every bad line, so the store heals.
    #[test]
    fn a_compaction_heals_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("file-claims.jsonl");
        let cap = 2;
        append_claim(&store, &claim("a.rs", 1), cap, DEFAULT_TTL_MS, 1).unwrap();
        let mut file = OpenOptions::new().append(true).open(&store).unwrap();
        file.write_all(b"{\"source\":\"observ").unwrap();
        file.write_all(b"\n\xff\xfe not utf-8 \n").unwrap();
        drop(file);
        assert_eq!(
            read_store(&store, 2, DEFAULT_TTL_MS, cap).unwrap().skipped,
            2
        );
        for index in 0..12u64 {
            let name = format!("{index:02}.rs");
            append_claim(
                &store,
                &claim(&name, 10 + index),
                cap,
                DEFAULT_TTL_MS,
                10 + index,
            )
            .unwrap();
        }
        let healed = read_store(&store, 30, DEFAULT_TTL_MS, cap).unwrap();
        assert_eq!(healed.skipped, 0, "{healed:?}");
        assert!(!healed.rows.is_empty(), "{healed:?}");
        let text = fs::read(&store).unwrap();
        assert!(
            std::str::from_utf8(&text).is_ok() && !text.windows(6).any(|w| w == b"observ\n"),
            "the bad lines were rewritten away"
        );
    }

    /// M6. One holder editing one file many times is one row, not a flood of
    /// rows that pushes everyone else out of the cap.
    #[test]
    fn repeated_edits_by_one_session_to_one_path_keep_only_the_newest_row() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("file-claims.jsonl");
        for ts in 1..=50u64 {
            append_claim(&store, &claim("a.rs", ts), DEFAULT_CAP, DEFAULT_TTL_MS, ts).unwrap();
        }
        append_claim(&store, &claim("b.rs", 60), DEFAULT_CAP, DEFAULT_TTL_MS, 60).unwrap();
        let read = read_store(&store, 61, DEFAULT_TTL_MS, DEFAULT_CAP).unwrap();
        let rows: Vec<_> = read
            .rows
            .iter()
            .map(|r| (r.path.as_str(), r.ts_ms))
            .collect();
        assert_eq!(rows, [("a.rs", 50), ("b.rs", 60)]);
    }

    /// M1. Readers take no lock: an exclusive holder (a compaction in
    /// progress) does not make a read fail.
    #[cfg(unix)]
    #[test]
    fn a_read_does_not_wait_for_the_claim_lock() {
        use std::os::unix::io::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("gitpulse").join("file-claims.jsonl");
        append_claim(&store, &claim("a.rs", 1), DEFAULT_CAP, DEFAULT_TTL_MS, 1).unwrap();
        let holder = OpenOptions::new()
            .read(true)
            .write(true)
            .open(store.with_extension("lock"))
            .unwrap();
        // SAFETY: `holder` is an open descriptor owned by this test.
        assert_eq!(unsafe { libc::flock(holder.as_raw_fd(), libc::LOCK_EX) }, 0);
        let started = std::time::Instant::now();
        let read = read_store(&store, 2, DEFAULT_TTL_MS, DEFAULT_CAP);
        let elapsed = started.elapsed();
        // SAFETY: as above.
        unsafe { libc::flock(holder.as_raw_fd(), libc::LOCK_UN) };
        assert_eq!(read.unwrap().rows.len(), 1);
        assert!(elapsed.as_millis() < LOCK_WAIT_MS as u128, "{elapsed:?}");
    }

    /// M1. Appends share the lock: threads appending together all succeed,
    /// across a compaction in the middle of them.
    #[test]
    fn concurrent_appends_at_the_compaction_threshold_all_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("gitpulse").join("file-claims.jsonl");
        let cap = 64;
        let now = 1_000_000u64;
        // Fill to just under the threshold so the first appends are cheap and a
        // compaction lands inside the run.
        let mut index = 0u64;
        while fs::metadata(&store).map(|m| m.len()).unwrap_or(0) + 400
            < cap as u64 * COMPACT_BYTES_PER_ROW
        {
            let name = format!("src/fill_{index:05}.rs");
            append_claim(
                &store,
                &claim(&name, now + index),
                cap,
                DEFAULT_TTL_MS,
                now + index,
            )
            .unwrap();
            index += 1;
        }
        let failures = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for thread in 0..6u64 {
                let (store, failures) = (&store, &failures);
                scope.spawn(move || {
                    for k in 0..40u64 {
                        let name = format!("src/t{thread}_{k:03}.rs");
                        let ts = now + 10_000 + thread * 100 + k;
                        if append_claim(store, &claim(&name, ts), cap, DEFAULT_TTL_MS, ts).is_err()
                        {
                            failures.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                });
            }
        });
        assert_eq!(failures.load(std::sync::atomic::Ordering::SeqCst), 0);
        let read = read_store(&store, now + 20_000, DEFAULT_TTL_MS, cap).unwrap();
        assert_eq!(read.skipped, 0, "{read:?}");
    }

    /// Security. The edit hook runs in every repository an agent edits, trusted
    /// or not. An untrusted one gets no `.git/gitpulse` directory, no lock file,
    /// no row, and a read says it was not looked at rather than "no claims".
    #[test]
    fn an_untrusted_repository_is_neither_written_nor_read() {
        let untrusted = tempfile::tempdir().unwrap();
        crate::test_support::git_in(untrusted.path(), &["--no-pager", "init", "-q"]);
        // A plain repository is inert and its claims are read; this one names a program.
        crate::test_support::name_a_program(untrusted.path());
        let read = read_for_worktree(untrusted.path(), 1).unwrap();
        assert!(read.untrusted && read.rows.is_empty(), "{read:?}");
        record_observed(untrusted.path(), "session-a", "a.rs", "/x", 1).unwrap();
        assert!(
            !untrusted.path().join(".git").join("gitpulse").exists(),
            "an untrusted repository's .git was written to"
        );

        let trusted = crate::test_support::git_repo();
        record_observed(trusted.path(), "session-a", "a.rs", "/x", now_ms()).unwrap();
        let read = read_for_worktree(trusted.path(), now_ms()).unwrap();
        assert!(!read.untrusted && read.rows.len() == 1, "{read:?}");
    }

    /// A compaction prepared from one file must not be committed over another.
    /// Here a second writer replaces the store between the first's read and its
    /// lock: the first copies nothing from its stale offsets, appends its claim
    /// to what is there, and no row of the new file is lost.
    #[cfg(unix)]
    #[test]
    fn a_compaction_made_from_a_replaced_file_appends_instead_of_committing() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("gitpulse").join("file-claims.jsonl");
        for i in 0..5u64 {
            let name = format!("old{i}.rs");
            append_claim(&store, &claim(&name, 100 + i), 8, DEFAULT_TTL_MS, 100 + i).unwrap();
        }
        let mut stale =
            prepare_compaction(&store, &[claim("new.rs", 200)], 8, DEFAULT_TTL_MS, 200).unwrap();
        // Another writer compacts and renames its file over the store.
        let other = prepare_compaction(&store, &[], 8, DEFAULT_TTL_MS, 201).unwrap();
        let mut other = other;
        let rewrote = with_lock_if_free(&store, Mode::Exclusive, Duration::ZERO, || {
            compact_locked(&store, &mut other, "", true, 0)
        })
        .unwrap();
        assert_eq!(rewrote, Some(true));
        let mut buffer = serde_json::to_string(&claim("new.rs", 200)).unwrap();
        buffer.push('\n');
        let attempt = with_lock_if_free(&store, Mode::Exclusive, Duration::ZERO, || {
            compact_locked(&store, &mut stale, &buffer, false, 0)
        })
        .unwrap();
        assert_eq!(attempt, Some(false), "the stale preparation was committed");
        let read = read_store(&store, 202, DEFAULT_TTL_MS, 8).unwrap();
        let mut paths: Vec<_> = read.rows.iter().map(|row| row.path.clone()).collect();
        paths.sort();
        assert_eq!(
            paths,
            ["new.rs", "old0.rs", "old1.rs", "old2.rs", "old3.rs", "old4.rs"],
            "{read:?}"
        );
        assert_eq!(read.skipped, 0, "{read:?}");
    }

    /// Under the exclusive lock whatever follows the last newline is a dead
    /// writer's fragment, so a repair leaves it out; and an append that finds
    /// the file ending mid-line repairs first and then appends its own row.
    #[test]
    fn a_repair_drops_a_fragment_after_the_last_newline_and_the_append_keeps_its_row() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("gitpulse").join("file-claims.jsonl");
        append_claim(&store, &claim("a.rs", 100), 8, DEFAULT_TTL_MS, 100).unwrap();
        let mut file = OpenOptions::new().append(true).open(&store).unwrap();
        file.write_all(b"{\"source\":\"observed\",\"ses").unwrap();
        drop(file);
        assert!(ends_mid_line(&store));
        append_claim(&store, &claim("b.rs", 101), 8, DEFAULT_TTL_MS, 101).unwrap();
        assert!(!ends_mid_line(&store));
        let read = read_store(&store, 102, DEFAULT_TTL_MS, 8).unwrap();
        let paths: Vec<_> = read.rows.iter().map(|row| row.path.as_str()).collect();
        assert_eq!((paths, read.skipped), (vec!["a.rs", "b.rs"], 0));
    }

    /// M1. A full-size store compacts rarely: a compaction keeps half the cap,
    /// so the appends after it do not rewrite the file again.
    #[test]
    fn a_compaction_leaves_room_so_the_next_appends_do_not_rewrite() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("file-claims.jsonl");
        let cap = 32;
        let mut rewrites = 0;
        let mut previous = 0u64;
        for index in 0..400u64 {
            let name = format!("src/some/longer/path/to/a/module_{index:04}.rs");
            append_claim(
                &store,
                &claim(&name, 1_000 + index),
                cap,
                DEFAULT_TTL_MS,
                1_000 + index,
            )
            .unwrap();
            let len = fs::metadata(&store).unwrap().len();
            if len < previous {
                rewrites += 1;
            }
            previous = len;
        }
        // 400 appends of ~200 byte rows into a 16 KiB threshold: a handful of
        // rewrites, not one per append.
        assert!(
            rewrites > 0 && rewrites < 40,
            "{rewrites} rewrites in 400 appends"
        );
    }

    /// A compaction checks that the store is still the file it read by that
    /// file's (device, inode). On ext4 a freed inode number goes to the very
    /// next file made: another writer's compaction renames its own file over
    /// the store, the old one is freed, and the next temporary file beside it
    /// takes the old number. Once that file is renamed over the store, a
    /// compaction prepared from the first read took it for the file it had
    /// read, copied what lay past its old offset, and renamed its own rows
    /// over it: every claim the newer file held before that offset was lost
    /// with every append `Ok` (`tests/claims_store_loss.rs` on ubuntu-latest,
    /// 107 claims). macOS (APFS) was never seen to hand a freed number on.
    #[cfg(unix)]
    #[test]
    fn a_compaction_never_takes_a_newer_file_that_reuses_the_read_files_inode_number() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("file-claims.jsonl");
        let cap = 4;
        let (threshold, _) = compaction_limits(cap);
        let row =
            |name: String| format!("{}\n", serde_json::to_string(&claim(&name, 1_000)).unwrap());
        let mut index = 0u64;
        while fs::metadata(&store).map_or(0, |meta| meta.len()) < threshold {
            append_plain(&store, &row(format!("old-{index:03}.rs"))).unwrap();
            index += 1;
        }
        let mut prepared = prepare_compaction(&store, &[], cap, DEFAULT_TTL_MS, 1_000).unwrap();
        let read_ino = fs::metadata(&store).unwrap().ino();

        // Another writer compacts: its file replaces the store, and the file
        // that was read is freed.
        let newer_rows = |tag: &str| -> String {
            (0..cap * 3)
                .map(|n| row(format!("{tag}-{n:03}-{}.rs", "x".repeat(40))))
                .collect()
        };
        let replacement = dir.path().join("replacement.tmp");
        fs::write(&replacement, newer_rows("replacement")).unwrap();
        fs::rename(&replacement, &store).unwrap();
        // Files made beside it until one is given the freed number, as ext4
        // does at once; that file then becomes the store.
        let mut reused = None;
        for attempt in 0..64 {
            let candidate = dir.path().join(format!("candidate-{attempt}.tmp"));
            fs::write(&candidate, newer_rows("reused")).unwrap();
            if fs::metadata(&candidate).unwrap().ino() == read_ino {
                reused = Some(candidate);
                break;
            }
        }
        if let Some(candidate) = &reused {
            fs::rename(candidate, &store).unwrap();
        }
        let before = on_disk_paths(&store);
        assert!(
            fs::metadata(&store).unwrap().len() >= prepared.end,
            "the newer file must be at least as long as the read, or the length check alone refuses it"
        );

        let rewritten = compact_locked(&store, &mut prepared, "", true, threshold).unwrap();
        let after = on_disk_paths(&store);
        let lost: Vec<_> = before.iter().filter(|path| !after.contains(path)).collect();
        assert!(
            !rewritten && lost.is_empty(),
            "a compaction from a read of another file replaced the store (inode number \
             {read_ino} reused: {}): {} newer claim(s) lost, first {:?}",
            reused.is_some(),
            lost.len(),
            lost.first()
        );
    }

    #[test]
    fn transfer_file_claims_revokes_from_observed_and_declared_and_records_to_without_degrading() {
        let repo = crate::test_support::git_repo();
        let root = repo.path();
        let sid_from = "aaaaaaaa-1111-4222-8333-444444444444";
        let sid_to = "bbbbbbbb-1111-4222-8333-444444444444";
        let wt_to = tempfile::tempdir().unwrap();
        let now = now_ms().saturating_sub(1_000);

        record_observed(
            root,
            sid_from,
            "src/handoff.rs",
            &root.display().to_string(),
            now,
        )
        .unwrap();
        record_observed(
            root,
            sid_from,
            "src/keep.rs",
            &root.display().to_string(),
            now,
        )
        .unwrap();

        let count = transfer_file_claims(
            root,
            &format!("claude:{sid_from}"),
            &format!("agy:{sid_to}"),
            wt_to.path(),
            &["./src/handoff.rs".to_string()],
        )
        .unwrap();
        assert_eq!(count, 1);

        let read = read_for_worktree(root, now_ms()).unwrap();
        assert_eq!(
            read.skipped, 0,
            "release markers must never read as skipped"
        );
        assert!(
            read.rows
                .iter()
                .any(|r| r.path == "src/keep.rs" && r.session_id.as_deref() == Some(sid_from)),
            "untransferred file claim must remain active: {read:?}"
        );
        assert!(
            !read
                .rows
                .iter()
                .any(|r| r.path == "src/handoff.rs" && r.session_id.as_deref() == Some(sid_from)),
            "from_session's observed claim on transferred file must be revoked: {read:?}"
        );
        let to_claim = read
            .rows
            .iter()
            .find(|r| {
                r.path == "src/handoff.rs" && r.run_id.as_deref() == Some(&format!("agy:{sid_to}"))
            })
            .expect("to_session declared claim recorded");
        assert_eq!(to_claim.source, ClaimSource::Declared);
        assert_eq!(to_claim.session_id.as_deref(), Some(sid_to));

        // A later edit by from_session (strictly newer timestamp) creates a fresh active claim.
        let later = now_ms() + 10;
        record_observed(
            root,
            sid_from,
            "src/handoff.rs",
            &root.display().to_string(),
            later,
        )
        .unwrap();
        let read_later = read_for_worktree(root, later).unwrap();
        assert!(
            read_later
                .rows
                .iter()
                .any(|r| r.path == "src/handoff.rs" && r.session_id.as_deref() == Some(sid_from)),
            "newer observed claim after release must remain active: {read_later:?}"
        );
    }

    #[test]
    fn release_markers_survive_compaction_and_untrusted_transfer_is_noop() {
        let untrusted = tempfile::tempdir().unwrap();
        crate::test_support::git_in(untrusted.path(), &["--no-pager", "init", "-q"]);
        assert_eq!(
            transfer_file_claims(
                untrusted.path(),
                "claude:a",
                "agy:b",
                untrusted.path(),
                &["a.rs".to_string()],
            )
            .unwrap(),
            0
        );
        assert!(!untrusted.path().join(".git").join("gitpulse").exists());

        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("file-claims.jsonl");
        let cap = 2;
        let ttl = 10_000;
        let now = 5_000u64;
        append_claims_with(
            &store,
            &[
                FileClaim {
                    source: ClaimSource::Observed,
                    session_id: Some("sess-from".into()),
                    run_id: None,
                    path: "keep.rs".into(),
                    worktree: "/wt".into(),
                    ts_ms: now,
                    cwd: None,
                },
                FileClaim {
                    source: ClaimSource::Observed,
                    session_id: Some("sess-from".into()),
                    run_id: None,
                    path: "drop.rs".into(),
                    worktree: "/wt".into(),
                    ts_ms: now,
                    cwd: None,
                },
            ],
            cap,
            ttl,
            now,
            false,
        )
        .unwrap();
        // Force a compaction via release marker + enough padding claims.
        let mut filler = Vec::new();
        for i in 0..8 {
            filler.push(FileClaim {
                source: ClaimSource::Observed,
                session_id: Some(format!("sess-other-{i}")),
                run_id: None,
                path: format!("f{i}.rs"),
                worktree: "/wt".into(),
                ts_ms: now + 1 + i,
                cwd: None,
            });
        }
        append_entries_with(
            &store,
            &filler,
            &[ReleasedMarker {
                released: true,
                holder: "sess-from".into(),
                path: "drop.rs".into(),
                ts_ms: now + 10,
            }],
            cap,
            ttl,
            now + 10,
            true,
        )
        .unwrap();
        let read = read_store(&store, now + 11, ttl, cap).unwrap();
        assert_eq!(read.skipped, 0);
        assert!(!read.rows.iter().any(|r| r.path == "drop.rs"));
    }

    #[test]
    fn claims_stamp_v1_read_legacy_unversioned_and_preserve_future_v2_rows_across_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("file-claims.jsonl");
        let now = 50_000u64;
        let ttl = 60_000u64;
        let cap = 16usize;

        // Seed a legacy unversioned row + a future v2 row with an unknown source variant.
        let legacy = r#"{"source":"observed","session_id":"sess-old","path":"legacy.rs","worktree":"/wt","ts_ms":49000}"#;
        let future = r#"{"v":2,"source":"predicted","session_id":"sess-new","path":"future.rs","worktree":"/wt","ts_ms":49500}"#;
        fs::write(&store, format!("{legacy}\n{future}\n")).unwrap();

        let read = read_store(&store, now, ttl, cap).unwrap();
        assert_eq!(
            read.skipped, 0,
            "future v2 row must not be counted as corrupt"
        );
        assert_eq!(
            read.future_rows, 1,
            "future v2 row must be counted on StoreRead"
        );
        assert!(
            read.degraded()
                .as_deref()
                .is_some_and(|d| d.contains("1 newer-schema claim line unreadable by this build")),
            "future v2 rows must surface as degraded: {:?}",
            read.degraded()
        );
        assert_eq!(read.rows.len(), 1);
        assert_eq!(read.rows[0].path, "legacy.rs");

        // Trigger a compaction rewrite (by appending enough rows + repair=true).
        let mut batch = Vec::new();
        for i in 0..8 {
            batch.push(claim(&format!("cur-{i}.rs"), now + 1 + i));
        }
        append_claims_repairing(&store, &batch, cap, ttl, now + 20).unwrap();

        // Force explicit compaction rewrite via prepare_compaction_with_releases.
        let mut prepared = prepare_compaction(&store, &[], cap, ttl, now + 25).unwrap();
        compact_locked(&store, &mut prepared, "", true, 0).unwrap();

        let raw = fs::read_to_string(&store).unwrap();
        assert!(
            raw.lines().any(|line| line == future),
            "future v2 claim line must be preserved verbatim across compaction; got:\n{raw}"
        );
        assert!(
            raw.lines()
                .filter(|line| line.contains("\"cur-0.rs\""))
                .all(|line| line.contains("\"v\":1")),
            "newly written rows must be stamped with v=1"
        );

        // When future v2 lines exceed the compaction byte budget (`keep_bytes / 4`),
        // evicted future lines must be accounted for in `EvictedMarker` (`dropped > 0`).
        let tiny_cap = 1usize;
        let big_pad = "p".repeat(600);
        let big_future = format!(
            r#"{{"v":2,"source":"predicted","session_id":"sess-new","path":"big.rs","worktree":"/wt","ts_ms":49500,"pad":"{big_pad}"}}"#
        );
        fs::write(&store, format!("{big_future}\n{big_future}\n")).unwrap();
        let mut prepared_small = prepare_compaction(&store, &[], tiny_cap, ttl, now + 30).unwrap();
        compact_locked(&store, &mut prepared_small, "", true, 0).unwrap();
        let after_evict = read_store(&store, now + 31, ttl, tiny_cap).unwrap();
        assert!(
            after_evict.dropped >= 1,
            "evicted future rows must increment dropped via EvictedMarker: {after_evict:?}"
        );
    }

    #[test]
    fn inferred_claims_use_schema_v1_and_deduplicate_against_observed_claims() {
        let now = 100_000u64;
        let rows = vec![
            FileClaim {
                source: ClaimSource::Declared,
                session_id: None,
                run_id: Some("inferred:codex:1234".into()),
                path: "src/lib.rs".into(),
                worktree: "/repo/wt-a".into(),
                ts_ms: now - 10,
                cwd: Some("/repo/wt-a".into()),
            },
            FileClaim {
                source: ClaimSource::Observed,
                session_id: Some("claude-sess-1".into()),
                run_id: None,
                path: "src/lib.rs".into(),
                worktree: "/repo/wt-a".into(),
                ts_ms: now,
                cwd: Some("/repo/wt-a".into()),
            },
            // Different worktree's inferred claim must NOT be deduplicated away.
            FileClaim {
                source: ClaimSource::Declared,
                session_id: None,
                run_id: Some("inferred:opencode:5678".into()),
                path: "src/lib.rs".into(),
                worktree: "/repo/wt-b".into(),
                ts_ms: now - 5,
                cwd: Some("/repo/wt-b".into()),
            },
            // Duplicate inferred claims in same worktree keep only newest.
            FileClaim {
                source: ClaimSource::Declared,
                session_id: None,
                run_id: Some("inferred:codex:1111".into()),
                path: "src/other.rs".into(),
                worktree: "/repo/wt-a".into(),
                ts_ms: now - 20,
                cwd: Some("/repo/wt-a".into()),
            },
            FileClaim {
                source: ClaimSource::Declared,
                session_id: None,
                run_id: Some("inferred:shared:wt-a".into()),
                path: "src/other.rs".into(),
                worktree: "/repo/wt-a".into(),
                ts_ms: now - 1,
                cwd: Some("/repo/wt-a".into()),
            },
        ];

        // Verify v1 serialization.
        let line = serialize_claim_line(&rows[0]).unwrap();
        assert!(line.contains("\"v\":1"), "{line}");
        assert!(
            line.contains("\"run_id\":\"inferred:codex:1234\""),
            "{line}"
        );
        assert!(is_inferred_claim(&rows[0]));
        assert!(!is_inferred_shared_claim(&rows[0]));
        assert!(is_inferred_shared_claim(&rows[4]));

        let deduped = deduplicate_inferred_claims(rows);
        assert_eq!(deduped.len(), 3, "{deduped:?}");
        assert!(deduped.iter().any(|c| c.worktree == "/repo/wt-a"
            && c.path == "src/lib.rs"
            && c.source == ClaimSource::Observed));
        assert!(!deduped
            .iter()
            .any(|c| c.worktree == "/repo/wt-a" && c.path == "src/lib.rs" && is_inferred_claim(c)));
        assert!(deduped
            .iter()
            .any(|c| c.worktree == "/repo/wt-b"
                && c.run_id.as_deref() == Some("inferred:opencode:5678")));
        assert!(deduped.iter().any(
            |c| c.path == "src/other.rs" && c.run_id.as_deref() == Some("inferred:shared:wt-a")
        ));
    }
}
