//! Process-wide LRU pool of `gix::ThreadSafeRepository` handles keyed per
//! canonical worktree path.
//!
//! Sharing `ThreadSafeRepository` handles across refreshes avoids reopening
//! packfiles, config, and repository metadata on every status, shortstat, or
//! ref read. Capacity scales dynamically with the active watched worktree
//! count between [`MIN_POOLED_REPOS`] (128) and [`MAX_POOLED_REPOS_CAP`] (256)
//! so multi-worktree sweeps do not thrash warm entries.
//!
//! Every entry point enforces `repository_trust::require_git_safe` and
//! `engine::process::check_in_process_admission`. Trust revocation evicts all
//! pooled handles sharing the revoked repository's `common_dir` (every sibling
//! worktree) or living under a revoked trusted folder.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::UNIX_EPOCH;

use crate::ipc_error::CommandError;

/// Floor capacity for pooled `gix` repository handles.
pub(crate) const MIN_POOLED_REPOS: usize = 128;

/// Hard upper bound for pooled `gix` repository handles.
pub(crate) const MAX_POOLED_REPOS_CAP: usize = 256;

static ACTIVE_WORKTREES: AtomicUsize = AtomicUsize::new(MIN_POOLED_REPOS);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    mtime_nanos: u128,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    fn capture(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        let mtime_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        #[cfg(unix)]
        let ino = std::os::unix::fs::MetadataExt::ino(&meta);
        Some(Self {
            len: meta.len(),
            mtime_nanos,
            #[cfg(unix)]
            ino,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ConfigStamp {
    common_config: Option<FileStamp>,
    worktree_config: Option<FileStamp>,
}

impl ConfigStamp {
    fn capture(common_dir: &Path, git_dir: &Path) -> Self {
        Self {
            common_config: FileStamp::capture(&common_dir.join("config")),
            worktree_config: if git_dir == common_dir {
                None
            } else {
                FileStamp::capture(&git_dir.join("config.worktree"))
            },
        }
    }
}

struct PooledRepo {
    repo: gix::ThreadSafeRepository,
    common_dir: PathBuf,
    git_dir: PathBuf,
    config_stamp: ConfigStamp,
    last_used_seq: u64,
}

#[derive(Default)]
struct PoolState {
    entries: HashMap<PathBuf, PooledRepo>,
    seq: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
}

/// Snapshot of pool counters for diagnostics and tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct GixPoolStats {
    pub len: usize,
    pub capacity: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

fn pool() -> &'static Mutex<PoolState> {
    static POOL: OnceLock<Mutex<PoolState>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(PoolState::default()))
}

fn canonical_key(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Current dynamic capacity of the pool (floor 128, ceiling 256).
pub(crate) fn effective_capacity() -> usize {
    ACTIVE_WORKTREES
        .load(Ordering::Relaxed)
        .clamp(MIN_POOLED_REPOS, MAX_POOLED_REPOS_CAP)
}

/// Records the active watched worktree count so the pool scales up dynamically
/// (bounded within `[MIN_POOLED_REPOS, MAX_POOLED_REPOS_CAP]`).
pub(crate) fn note_active_worktrees(count: usize) {
    let target = count.clamp(MIN_POOLED_REPOS, MAX_POOLED_REPOS_CAP);
    ACTIVE_WORKTREES.fetch_max(target, Ordering::Relaxed);
}

/// Opens (or reuses a pooled) thread-local `gix::Repository` for `dir` after
/// enforcing repository trust and host-load admission.
///
/// Returns `Err` when trust or host-load admission refuses the read, `Ok(None)`
/// when `gix` cannot open `dir` (so callers fall back to `git_cli`), and
/// `Ok(Some(repo))` on success.
pub(crate) fn open_repo(
    dir: &Path,
    admission_label: &str,
) -> Result<Option<gix::Repository>, CommandError> {
    crate::repository_trust::require_git_safe(dir)?;
    crate::engine::process::check_in_process_admission(admission_label)?;

    let key = canonical_key(dir);
    {
        let mut state = pool().lock().unwrap_or_else(PoisonError::into_inner);
        let stale = if let Some(entry) = state.entries.get(&key) {
            ConfigStamp::capture(&entry.common_dir, &entry.git_dir) != entry.config_stamp
        } else {
            false
        };
        if stale {
            state.entries.remove(&key);
        } else if state.entries.contains_key(&key) {
            state.seq = state.seq.wrapping_add(1);
            let next_seq = state.seq;
            state.hits = state.hits.saturating_add(1);
            if let Some(entry) = state.entries.get_mut(&key) {
                entry.last_used_seq = next_seq;
                return Ok(Some(entry.repo.to_thread_local()));
            }
        }
    }

    let Ok(repo) = gix::open(dir) else {
        return Ok(None);
    };
    let common_dir = canonical_key(repo.common_dir());
    let git_dir = canonical_key(repo.git_dir());
    let config_stamp = ConfigStamp::capture(&common_dir, &git_dir);
    let sync_repo = repo.into_sync();
    let local = sync_repo.to_thread_local();

    let cap = effective_capacity();
    let mut state = pool().lock().unwrap_or_else(PoisonError::into_inner);
    state.misses = state.misses.saturating_add(1);
    while state.entries.len() >= cap && !state.entries.contains_key(&key) {
        let victim = state
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used_seq)
            .map(|(k, _)| k.clone());
        if let Some(victim) = victim {
            state.entries.remove(&victim);
            state.evictions = state.evictions.saturating_add(1);
        } else {
            break;
        }
    }
    state.seq = state.seq.wrapping_add(1);
    let next_seq = state.seq;
    state.entries.insert(
        key,
        PooledRepo {
            repo: sync_repo,
            common_dir,
            git_dir,
            config_stamp,
            last_used_seq: next_seq,
        },
    );
    Ok(Some(local))
}

/// Evicts every pooled handle belonging to the repository family rooted at
/// `common_dir` (the main checkout and all linked worktrees).
pub(crate) fn evict_repository_family(common_dir: &Path) {
    let target = canonical_key(common_dir);
    let mut state = pool().lock().unwrap_or_else(PoisonError::into_inner);
    state
        .entries
        .retain(|key, entry| entry.common_dir != target && key != &target);
}

/// Evicts every pooled handle whose worktree or `common_dir` lives inside
/// `folder` (used when a trusted folder is revoked).
pub(crate) fn evict_under_folder(folder: &Path) {
    let target = canonical_key(folder);
    let mut state = pool().lock().unwrap_or_else(PoisonError::into_inner);
    state
        .entries
        .retain(|key, entry| !key.starts_with(&target) && !entry.common_dir.starts_with(&target));
}

#[cfg(test)]
pub(crate) fn pool_stats() -> GixPoolStats {
    let state = pool().lock().unwrap_or_else(PoisonError::into_inner);
    GixPoolStats {
        len: state.entries.len(),
        capacity: effective_capacity(),
        hits: state.hits,
        misses: state.misses,
        evictions: state.evictions,
    }
}

#[cfg(test)]
pub(crate) fn reset_for_tests() {
    let mut state = pool().lock().unwrap_or_else(PoisonError::into_inner);
    state.entries.clear();
    state.seq = 0;
    state.hits = 0;
    state.misses = 0;
    state.evictions = 0;
    ACTIVE_WORKTREES.store(MIN_POOLED_REPOS, Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn contains_worktree(dir: &Path) -> bool {
    let key = canonical_key(dir);
    pool()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entries
        .contains_key(&key)
}
