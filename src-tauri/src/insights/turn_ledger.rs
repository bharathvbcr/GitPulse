//! Repo-local append-only turn path ledger (`<git-common-dir>/gitpulse/turn-paths.jsonl`).
//!
//! Records the repo-relative paths touched by each worktree at agent turn
//! boundaries (or when a worktree's `HEAD` advances relative to `default_base`),
//! following the store discipline of [`super::claims`]:
//!
//! * Every row is a single JSONL line terminated with `\n`, written under a
//!   cross-process shared lock (`turn-paths.lock`) so concurrent hooks across
//!   worktrees do not block each other or interleave bytes.
//! * Readers take no lock and never write. Torn or corrupt lines are skipped
//!   and counted so one bad line never fails a read or reads as clean.
//! * Compaction takes an exclusive lock and atomically replaces the store via
//!   temp file + rename, keeping at most [`MAX_ENTRIES`] live rows within the
//!   7-day retention window ([`TURN_LEDGER_TTL_MS`]).
//! * Untrusted repositories are neither read nor written.
//! * Reconciliation against current `HEAD` and `default_base` automatically
//!   clears entries once a branch lands on `default_base` (is an ancestor of
//!   `base_oid`), and falls back to a plain-Git `HEAD` diff when commits were
//!   made outside any agent hook.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::engine::git_cli::{git_captured, resolve_git_common_dir, validate_repo_git_safe};
use crate::engine::git_reader::default_base;
use crate::engine::git_writer::validate_oid;

/// Schema version of rows in `turn-paths.jsonl`.
pub const TURN_LEDGER_SCHEMA_VERSION: u32 = 1;
/// Retention window for turn path entries (7 days, matching `TURN_EXPIRY_SECS`).
pub const TURN_LEDGER_TTL_MS: u64 = 7 * 24 * 3600 * 1000;
/// Maximum live rows retained on compaction.
pub const MAX_ENTRIES: usize = 1024;
/// Maximum repo-relative paths stored in a single turn entry.
pub const MAX_PATHS_PER_ENTRY: usize = 512;
/// Maximum bytes read from the store (tail-bounded on oversized files).
const MAX_STORE_BYTES: u64 = 4 * 1024 * 1024;
/// Compact when the file exceeds this size in bytes.
const COMPACT_THRESHOLD_BYTES: u64 = 512 * 1024;
/// Maximum bytes for a single serialized JSONL line.
const MAX_LINE_BYTES: usize = 64 * 1024;
/// Bounded wait for acquiring the cross-process file lock.
const LOCK_WAIT: Duration = Duration::from_millis(50);

/// One turn path summary row in `turn-paths.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnPathEntry {
    pub v: u32,
    /// Canonical worktree path.
    pub worktree: String,
    /// Short branch name, or `None` when detached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// `HEAD` commit OID when the turn or advance was recorded.
    pub head: String,
    /// `default_base` commit OID when recorded, if resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_oid: Option<String>,
    /// Event that emitted this row (`turn_start`, `turn_end`, `head_advance`).
    pub event: String,
    /// Optional hidden ref (`refs/gitpulse/turns/<key>/<stamp>`) when a full
    /// tree checkpoint was also written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_ref: Option<String>,
    /// Optional sanitized session identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Optional agent kind label (`claude`, `codex`, `cursor`, `agy`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_kind: Option<String>,
    /// Normalized repo-relative paths touched in this turn (committed since
    /// `default_base` plus uncommitted changes), bounded by
    /// [`MAX_PATHS_PER_ENTRY`].
    pub paths: Vec<String>,
    /// True when `paths` was truncated at [`MAX_PATHS_PER_ENTRY`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paths_truncated: bool,
    /// Unix timestamp in milliseconds.
    pub ts_ms: u64,
}

/// Result of a lock-free read of `turn-paths.jsonl`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnLedgerRead {
    pub entries: Vec<TurnPathEntry>,
    /// Torn or unparseable lines skipped during the read.
    pub skipped: usize,
    /// True when the repository is untrusted (store not read).
    pub untrusted: bool,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Path of the turn path ledger under `<git-common-dir>/gitpulse/`.
pub fn store_path(git_common_dir: &Path) -> PathBuf {
    git_common_dir.join("gitpulse").join("turn-paths.jsonl")
}

fn lock_path(store: &Path) -> PathBuf {
    store.with_extension("lock")
}

/// Normalizes a repo-relative path to forward slashes with no leading `./`.
pub fn normalize_rel_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed.trim_start_matches("./");
    if stripped.is_empty() || stripped.starts_with('/') || stripped.contains('\0') {
        return None;
    }
    if stripped.split('/').any(|seg| seg == "..") {
        return None;
    }
    Some(stripped.to_string())
}

fn is_tool_state_path(path: &str) -> bool {
    path == ".devcouncil"
        || path.starts_with(".devcouncil/")
        || path == ".devmap"
        || path.starts_with(".devmap/")
}

fn is_env_leaf(path: &str) -> bool {
    let leaf = path.rsplit('/').next().unwrap_or(path);
    leaf.starts_with(".env")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockMode {
    Shared,
    Exclusive,
}

struct FileLockGuard {
    file: File,
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn try_acquire_file_lock(
    path: &Path,
    mode: LockMode,
    wait: Duration,
) -> Result<Option<FileLockGuard>, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("cannot open lock {}: {e}", path.display()))?;
    let deadline = Instant::now() + wait;
    loop {
        let attempt = match mode {
            LockMode::Shared => file.try_lock_shared(),
            LockMode::Exclusive => file.try_lock(),
        };
        match attempt {
            Ok(()) => return Ok(Some(FileLockGuard { file })),
            Err(fs::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Ok(None);
                }
                std::thread::yield_now();
            }
            Err(fs::TryLockError::Error(e)) => {
                return Err(format!("lock {} failed: {e}", path.display()));
            }
        }
    }
}

fn with_store_lock<T>(
    store: &Path,
    mode: LockMode,
    wait: Duration,
    body: impl FnOnce() -> Result<T, String>,
) -> Result<Option<T>, String> {
    static COMPACT_MUTEX: Mutex<()> = Mutex::new(());
    let _local = if mode == LockMode::Exclusive {
        Some(
            COMPACT_MUTEX
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    } else {
        None
    };
    let Some(_guard) = try_acquire_file_lock(&lock_path(store), mode, wait)? else {
        return Ok(None);
    };
    body().map(Some)
}

/// Appends one entry to `store`, compacting under an exclusive lock if the
/// store exceeds [`COMPACT_THRESHOLD_BYTES`].
pub fn append_entry(store: &Path, entry: &TurnPathEntry) -> Result<(), String> {
    let mut line = serde_json::to_string(entry).map_err(|e| e.to_string())?;
    if line.len() > MAX_LINE_BYTES {
        return Err("turn path ledger row exceeds size limit".into());
    }
    line.push('\n');
    if let Some(parent) = store.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let appended = with_store_lock(store, LockMode::Shared, LOCK_WAIT, || {
        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(store)
            .map_err(|e| format!("cannot open {}: {e}", store.display()))?;
        file.write_all(line.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", store.display()))
    })?;
    if appended.is_none() {
        return Err(format!(
            "timed out waiting for turn path ledger lock {}",
            lock_path(store).display()
        ));
    }

    let len = fs::metadata(store).map(|m| m.len()).unwrap_or(0);
    if len >= COMPACT_THRESHOLD_BYTES {
        let _ = compact_store(store, entry.ts_ms);
    }
    Ok(())
}

fn compact_store(store: &Path, now_ms: u64) -> Result<bool, String> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let compacted = with_store_lock(store, LockMode::Exclusive, Duration::ZERO, || {
        let len = fs::metadata(store).map(|m| m.len()).unwrap_or(0);
        if len < COMPACT_THRESHOLD_BYTES {
            return Ok(false);
        }
        let read = read_store(store, now_ms)?;
        let mut kept = read.entries;
        if kept.len() > MAX_ENTRIES {
            let drop_count = kept.len().saturating_sub(MAX_ENTRIES);
            kept.drain(0..drop_count);
        }
        let mut buf = String::new();
        for row in &kept {
            if let Ok(text) = serde_json::to_string(row) {
                if text.len() <= MAX_LINE_BYTES {
                    buf.push_str(&text);
                    buf.push('\n');
                }
            }
        }
        let tmp = store.with_extension(format!(
            "jsonl.{}.{}.tmp",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let write_res = opts
            .open(&tmp)
            .and_then(|mut f| f.write_all(buf.as_bytes()));
        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(format!("cannot write compacted ledger: {e}"));
        }
        if let Err(e) = fs::rename(&tmp, store) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("cannot replace ledger {}: {e}", store.display()));
        }
        Ok(true)
    })?;
    Ok(compacted.unwrap_or(false))
}

/// Lock-free, read-only parse of `store`. Never writes or repairs.
pub fn read_store(store: &Path, now_ms: u64) -> Result<TurnLedgerRead, String> {
    let mut file = match File::open(store) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(TurnLedgerRead::default());
        }
        Err(e) => return Err(format!("cannot open {}: {e}", store.display())),
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut bytes = Vec::new();
    let mut skipped_partial_head = false;
    if len > MAX_STORE_BYTES {
        let start = len.saturating_sub(MAX_STORE_BYTES);
        file.seek(SeekFrom::Start(start))
            .map_err(|e| format!("cannot seek {}: {e}", store.display()))?;
        skipped_partial_head = true;
    }
    file.take(MAX_STORE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read {}: {e}", store.display()))?;

    let mut slice = bytes.as_slice();
    if skipped_partial_head {
        if let Some(pos) = slice.iter().position(|&b| b == b'\n') {
            slice = &slice[pos + 1..];
        } else {
            return Ok(TurnLedgerRead {
                entries: Vec::new(),
                skipped: 1,
                untrusted: false,
            });
        }
    }

    let mut entries = Vec::new();
    let mut skipped = 0usize;
    let cutoff = now_ms.saturating_sub(TURN_LEDGER_TTL_MS);
    for raw_line in slice.split(|&b| b == b'\n') {
        if raw_line.is_empty() {
            continue;
        }
        // A line without a trailing newline at EOF is a torn write.
        let line_end = raw_line.as_ptr() as usize + raw_line.len();
        let slice_end = slice.as_ptr() as usize + slice.len();
        if line_end == slice_end && !slice.ends_with(b"\n") {
            skipped += 1;
            continue;
        }
        if raw_line.len() > MAX_LINE_BYTES {
            skipped += 1;
            continue;
        }
        let Ok(text) = std::str::from_utf8(raw_line) else {
            skipped += 1;
            continue;
        };
        match serde_json::from_str::<TurnPathEntry>(text) {
            Ok(entry) if entry.v == TURN_LEDGER_SCHEMA_VERSION => {
                if entry.ts_ms >= cutoff {
                    entries.push(entry);
                }
            }
            _ => skipped += 1,
        }
    }
    Ok(TurnLedgerRead {
        entries,
        skipped,
        untrusted: false,
    })
}

/// Resolves `<git-common-dir>` directly from `<worktree>/.git` without spawning
/// a `git` subprocess. Returns `None` if `worktree` is not a worktree root
/// (e.g. a subdirectory), allowing callers to fall back to `git rev-parse`.
pub fn resolve_git_common_dir_fast(worktree: &Path) -> Option<PathBuf> {
    let dot_git = worktree.join(".git");
    let meta = fs::metadata(&dot_git).ok()?;
    if meta.is_dir() {
        return Some(fs::canonicalize(&dot_git).unwrap_or(dot_git));
    }
    if !meta.is_file() {
        return None;
    }
    let content = fs::read_to_string(&dot_git).ok()?;
    let raw_gitdir = content.trim().strip_prefix("gitdir:")?.trim();
    if raw_gitdir.is_empty() {
        return None;
    }
    let gitdir_path = Path::new(raw_gitdir);
    let gitdir = if gitdir_path.is_absolute() {
        gitdir_path.to_path_buf()
    } else {
        worktree.join(gitdir_path)
    };
    let commondir_file = gitdir.join("commondir");
    let common = if let Ok(raw_common) = fs::read_to_string(&commondir_file) {
        let trimmed = raw_common.trim();
        if trimmed.is_empty() {
            gitdir
        } else {
            let p = Path::new(trimmed);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                gitdir.join(p)
            }
        }
    } else {
        gitdir
    };
    Some(fs::canonicalize(&common).unwrap_or(common))
}

fn read_ref_oid_from_common_dir(common_dir: &Path, ref_name: &str) -> Option<String> {
    let mut current = ref_name.to_string();
    for _ in 0..4 {
        let loose = common_dir.join(&current);
        if let Ok(content) = fs::read_to_string(&loose) {
            let trimmed = content.trim();
            if let Some(target) = trimmed.strip_prefix("ref:") {
                let next = target.trim();
                if next.is_empty() || next.contains("..") {
                    return None;
                }
                current = next.to_string();
                continue;
            }
            if validate_oid(trimmed).is_ok() {
                return Some(trimmed.to_string());
            }
            return None;
        }
        break;
    }
    let packed = fs::read_to_string(common_dir.join("packed-refs")).ok()?;
    for line in packed.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('^') {
            continue;
        }
        if let Some((oid, name)) = trimmed.split_once(' ') {
            if name.trim() == current && validate_oid(oid).is_ok() {
                return Some(oid.to_string());
            }
        }
    }
    None
}

/// Lock-free read of the repository family's turn path ledger for `worktree`.
/// Returns `untrusted: true` (and empty entries) for untrusted repositories.
pub fn read_for_worktree(worktree: &Path, now_ms: u64) -> Result<TurnLedgerRead, String> {
    if crate::repository_trust::require(worktree).is_err() {
        return Ok(TurnLedgerRead {
            entries: Vec::new(),
            skipped: 0,
            untrusted: true,
        });
    }
    let common = if let Some(fast) = resolve_git_common_dir_fast(worktree) {
        fast
    } else {
        let repo = validate_repo_git_safe(&worktree.to_string_lossy())
            .map_err(|e| e.message().to_string())?;
        resolve_git_common_dir(&repo).map_err(|e| e.message().to_string())?
    };
    read_store(&store_path(&common), now_ms)
}

/// Resolves the repository's `default_base` commit OID without spawning `git`
/// when standard refs (`origin/HEAD`, `main`, `master`) are present on disk.
pub fn resolve_default_base_oid_fast(worktree: &Path) -> Option<String> {
    let common = resolve_git_common_dir_fast(worktree)?;
    for candidate in [
        "refs/remotes/origin/HEAD",
        "refs/heads/main",
        "refs/heads/master",
        "refs/remotes/origin/main",
        "refs/remotes/origin/master",
    ] {
        if let Some(oid) = read_ref_oid_from_common_dir(&common, candidate) {
            return Some(oid);
        }
    }
    None
}

/// Resolves the repository's `default_base` commit OID, if available.
pub fn resolve_default_base_oid(repo: &Path) -> Option<String> {
    resolve_default_base_oid_fast(repo).or_else(|| {
        let base = default_base(repo);
        base.base.map(|(_, oid)| oid)
    })
}

/// Returns `Ok(true)` if `head` is an ancestor of `base_oid` (meaning the
/// branch has landed on `default_base`).
pub fn is_ancestor(repo: &Path, head: &str, base_oid: &str) -> Result<bool, String> {
    if head.is_empty() || base_oid.is_empty() {
        return Ok(false);
    }
    if head == base_oid {
        return Ok(true);
    }
    validate_oid(head).map_err(|e| e.message().to_string())?;
    validate_oid(base_oid).map_err(|e| e.message().to_string())?;
    let run = git_captured(repo, &["merge-base", "--is-ancestor", head, base_oid])
        .and_then(|r| r.require_complete("git"))
        .map_err(|e| e.message().to_string())?;
    if run.success {
        Ok(true)
    } else if run.status_code == 1 {
        Ok(false)
    } else {
        Err(format!(
            "git merge-base --is-ancestor failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        ))
    }
}

/// Plain-Git `HEAD`-diff fallback: returns the repo-relative paths committed on
/// `head` relative to `base_oid` (`git diff --name-only -z <base_oid>...<head>`),
/// or `Ok(None)` when `head` is equal to or already an ancestor of `base_oid`.
pub fn committed_paths_since_base(
    repo: &Path,
    base_oid: &str,
    head: &str,
) -> Result<Option<(Vec<String>, bool)>, String> {
    if head.is_empty() || base_oid.is_empty() || head == base_oid {
        return Ok(None);
    }
    validate_oid(base_oid).map_err(|e| e.message().to_string())?;
    validate_oid(head).map_err(|e| e.message().to_string())?;
    if is_ancestor(repo, head, base_oid)? {
        return Ok(None);
    }
    let range = format!("{base_oid}...{head}");
    let run = git_captured(
        repo,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-ext-diff",
            "--no-textconv",
            &range,
            "--",
        ],
    )
    .and_then(|r| r.require_complete("git"))
    .map_err(|e| e.message().to_string())?;
    if !run.success {
        return Err(format!(
            "git diff --name-only failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        ));
    }
    let mut set = BTreeSet::new();
    let mut truncated = false;
    for chunk in run.stdout.split(|&b| b == 0) {
        if chunk.is_empty() {
            continue;
        }
        let Ok(raw) = std::str::from_utf8(chunk) else {
            continue;
        };
        let Some(norm) = normalize_rel_path(raw) else {
            continue;
        };
        if is_tool_state_path(&norm) {
            continue;
        }
        if set.len() >= MAX_PATHS_PER_ENTRY && !set.contains(&norm) {
            truncated = true;
            break;
        }
        set.insert(norm);
    }
    Ok(Some((set.into_iter().collect(), truncated)))
}

/// Collects uncommitted dirty paths in `repo` (excluding tool state and
/// untracked `.env*` files) for the turn path summary.
fn dirty_paths_for_ledger(repo: &Path) -> Vec<String> {
    let Ok(run) = git_captured(repo, &["status", "--porcelain=v1", "-z", "-uall"])
        .and_then(|r| r.require_complete("git"))
    else {
        return Vec::new();
    };
    if !run.success {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut parts = run.stdout.split(|&b| b == 0);
    while let Some(entry) = parts.next() {
        if entry.len() < 4 {
            continue;
        }
        let status = &entry[..2];
        let path_bytes = &entry[3..];
        let is_rename_or_copy =
            matches!(status[0], b'R' | b'C') || matches!(status[1], b'R' | b'C');
        let orig_bytes = if is_rename_or_copy {
            parts.next()
        } else {
            None
        };
        for candidate in std::iter::once(path_bytes).chain(orig_bytes) {
            let Ok(raw) = std::str::from_utf8(candidate) else {
                continue;
            };
            let Some(norm) = normalize_rel_path(raw) else {
                continue;
            };
            if is_tool_state_path(&norm) {
                continue;
            }
            if status == b"??" && is_env_leaf(&norm) {
                continue;
            }
            out.push(norm);
        }
    }
    out
}

/// Collects the union of committed paths (since `base_oid`) and dirty paths
/// for `repo`, sorted, deduplicated, and bounded at [`MAX_PATHS_PER_ENTRY`].
pub fn collect_turn_paths(repo: &Path, base_oid: Option<&str>, head: &str) -> (Vec<String>, bool) {
    let mut set = BTreeSet::new();
    let mut truncated = false;
    if let Some(base) = base_oid {
        if let Ok(Some((committed, c_trunc))) = committed_paths_since_base(repo, base, head) {
            truncated |= c_trunc;
            for p in committed {
                if set.len() >= MAX_PATHS_PER_ENTRY {
                    truncated = true;
                    break;
                }
                set.insert(p);
            }
        }
    }
    if !truncated {
        for p in dirty_paths_for_ledger(repo) {
            if set.len() >= MAX_PATHS_PER_ENTRY && !set.contains(&p) {
                truncated = true;
                break;
            }
            set.insert(p);
        }
    }
    (set.into_iter().collect(), truncated)
}

/// Records one turn path summary row for `repo` (a trusted worktree).
#[allow(clippy::too_many_arguments)]
pub fn record_turn_paths(
    repo: &Path,
    branch: Option<&str>,
    head: &str,
    event: &str,
    checkpoint_ref: Option<&str>,
    session_id: Option<&str>,
    agent_kind: Option<&str>,
    ts_ms: u64,
) -> Result<TurnPathEntry, String> {
    if crate::repository_trust::require(repo).is_err() {
        return Err("repository is not trusted".into());
    }
    let common = resolve_git_common_dir(repo).map_err(|e| e.message().to_string())?;
    let base_oid = resolve_default_base_oid(repo);
    let (paths, paths_truncated) = collect_turn_paths(repo, base_oid.as_deref(), head);
    let canon_wt = fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    let entry = TurnPathEntry {
        v: TURN_LEDGER_SCHEMA_VERSION,
        worktree: canon_wt.to_string_lossy().into_owned(),
        branch: branch
            .map(|b| b.strip_prefix("refs/heads/").unwrap_or(b).to_string())
            .filter(|b| !b.is_empty()),
        head: head.to_string(),
        base_oid,
        event: event.to_string(),
        checkpoint_ref: checkpoint_ref.map(str::to_string),
        session_id: session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        agent_kind: agent_kind
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        paths,
        paths_truncated,
        ts_ms,
    };
    append_entry(&store_path(&common), &entry)?;
    Ok(entry)
}

/// Looks up the newest ledger entry matching `(worktree, head, base_oid)`.
pub fn find_matching_entry<'a>(
    entries: &'a [TurnPathEntry],
    worktree: &str,
    head: &str,
    base_oid: &str,
) -> Option<&'a TurnPathEntry> {
    entries.iter().rev().find(|entry| {
        entry.head == head
            && entry.base_oid.as_deref() == Some(base_oid)
            && super::same_path(&entry.worktree, worktree)
    })
}

/// Reconciles a worktree's unmerged committed/checkpointed paths against
/// `base_oid`:
/// 1. If `wt_head == base_oid` or `wt_head` is an ancestor of `base_oid`
///    (branch landed on `default_base`), returns `Ok(Vec::new())`.
/// 2. If `entries` already holds a row for `(wt_path, wt_head, base_oid)`,
///    returns its recorded paths without spawning `git diff`.
/// 3. Otherwise falls back to plain-Git `git diff --name-only -z <base_oid>...<wt_head>`.
pub fn unmerged_paths_for_worktree(
    wt_path: &str,
    wt_head: &str,
    base_oid: &str,
    entries: &[TurnPathEntry],
) -> Result<(Vec<String>, bool), String> {
    if wt_head.is_empty() || base_oid.is_empty() || wt_head == base_oid {
        return Ok((Vec::new(), false));
    }
    let repo = Path::new(wt_path);
    if is_ancestor(repo, wt_head, base_oid)? {
        return Ok((Vec::new(), false));
    }
    if let Some(entry) = find_matching_entry(entries, wt_path, wt_head, base_oid) {
        return Ok((entry.paths.clone(), entry.paths_truncated));
    }
    match committed_paths_since_base(repo, base_oid, wt_head)? {
        Some((paths, truncated)) => Ok((paths, truncated)),
        None => Ok((Vec::new(), false)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(wt: &str, head: &str, base: &str, path: &str, ts_ms: u64) -> TurnPathEntry {
        TurnPathEntry {
            v: TURN_LEDGER_SCHEMA_VERSION,
            worktree: wt.to_string(),
            branch: Some("feat/auth".to_string()),
            head: head.to_string(),
            base_oid: Some(base.to_string()),
            event: "turn_end".to_string(),
            checkpoint_ref: None,
            session_id: Some("sess-1".to_string()),
            agent_kind: Some("claude".to_string()),
            paths: vec![path.to_string()],
            paths_truncated: false,
            ts_ms,
        }
    }

    #[test]
    fn append_read_skips_torn_lines_and_respects_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("turn-paths.jsonl");
        let now = 1_750_000_000_000u64;
        let old = now - TURN_LEDGER_TTL_MS - 10_000;

        append_entry(&store, &sample_entry("/wt/a", "aaa", "bbb", "old.rs", old)).unwrap();
        append_entry(&store, &sample_entry("/wt/a", "ccc", "bbb", "auth.rs", now)).unwrap();

        // Append a corrupt line and a torn unterminated fragment.
        {
            let mut f = OpenOptions::new().append(true).open(&store).unwrap();
            f.write_all(b"{not valid json}\n").unwrap();
            f.write_all(b"{\"v\":1,\"worktree\":\"/wt/torn\"").unwrap();
        }

        let read = read_store(&store, now).unwrap();
        assert_eq!(read.entries.len(), 1);
        assert_eq!(read.entries[0].paths, vec!["auth.rs"]);
        assert_eq!(read.skipped, 2);
    }

    #[test]
    fn concurrent_appends_produce_zero_corrupt_lines() {
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(dir.path().join("turn-paths.jsonl"));
        let now = 1_750_000_000_000u64;

        let handles: Vec<_> = (0..8)
            .map(|worker| {
                let store = std::sync::Arc::clone(&store);
                std::thread::spawn(move || {
                    for i in 0..10 {
                        let entry = sample_entry(
                            &format!("/wt/{worker}"),
                            &format!("{worker:040x}"),
                            "0000000000000000000000000000000000000000",
                            &format!("src/file_{worker}_{i}.rs"),
                            now + i,
                        );
                        append_entry(&store, &entry).expect("append_entry");
                    }
                })
            })
            .collect();

        for h in handles {
            h.join().unwrap();
        }
        let read = read_store(&store, now + 100).unwrap();
        assert_eq!(read.skipped, 0, "no torn or interleaved lines");
        assert_eq!(read.entries.len(), 80);
    }

    #[test]
    fn normalize_rel_path_rejects_traversal_and_absolute() {
        assert_eq!(
            normalize_rel_path("./src\\auth.rs").as_deref(),
            Some("src/auth.rs")
        );
        assert_eq!(normalize_rel_path("/etc/passwd"), None);
        assert_eq!(normalize_rel_path("../secret.rs"), None);
        assert_eq!(normalize_rel_path(""), None);
    }
}
