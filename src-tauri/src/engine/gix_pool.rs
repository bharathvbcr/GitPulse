// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Process-wide LRU pool of `gix::ThreadSafeRepository` handles keyed per
//! canonical worktree path.
//!
//! Sharing `ThreadSafeRepository` handles across refreshes avoids reopening
//! packfiles, config, and repository metadata on every status, shortstat, ref,
//! config, or commit-ancestry read. Capacity scales dynamically with the active
//! watched worktree count between [`MIN_POOLED_REPOS`] (128) and
//! [`MAX_POOLED_REPOS_CAP`] (256) so multi-worktree sweeps do not thrash warm
//! entries.
//!
//! Every entry point enforces `repository_trust::require_git_safe` and
//! `engine::process::check_in_process_admission`. Trust revocation evicts all
//! pooled handles sharing the revoked repository's `common_dir` (every sibling
//! worktree) or living under a revoked trusted folder.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use gix::bstr::ByteSlice;

use crate::engine::ref_cache::{user_config_paths, FileIdentity};
use crate::ipc_error::CommandError;

/// Floor capacity for pooled `gix` repository handles.
pub(crate) const MIN_POOLED_REPOS: usize = 128;

/// Hard upper bound for pooled `gix` repository handles.
pub(crate) const MAX_POOLED_REPOS_CAP: usize = 256;

/// Upper bound on commits traversed during in-process ancestry / ahead-behind
/// walks before falling back to `git_cli`.
const MAX_AHEAD_BEHIND_WALK: usize = 50_000;

static ACTIVE_WORKTREES_HIGHWATER: AtomicUsize = AtomicUsize::new(MIN_POOLED_REPOS);
static WATCHED_WORKTREES: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
struct ConfigStamp {
    entries: Vec<(PathBuf, Option<FileIdentity>)>,
}

impl ConfigStamp {
    fn capture(common_dir: &Path, git_dir: &Path) -> Self {
        let mut entries = Vec::with_capacity(12);
        let mut paths = Vec::with_capacity(3);
        paths.push(common_dir.join("config"));
        if git_dir != common_dir {
            paths.push(git_dir.join("config.worktree"));
        }
        paths.push(common_dir.join("objects").join("info").join("alternates"));
        for file in paths {
            let id = FileIdentity::at(&file);
            entries.push((file, id));
        }
        for file in user_config_paths() {
            let id = FileIdentity::at(&file);
            entries.push((file, id));
        }
        Self { entries }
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

/// Updates the active watched worktree count used to dynamically size the pool
/// and `diff_stamp` cache.
pub(crate) fn set_active_worktrees(count: usize) {
    WATCHED_WORKTREES.store(count, Ordering::Relaxed);
}

/// Returns the last reported active watched worktree count.
pub(crate) fn active_worktrees() -> usize {
    WATCHED_WORKTREES.load(Ordering::Relaxed)
}

/// Current dynamic capacity of the pool (floor 128, ceiling 256).
pub(crate) fn effective_capacity() -> usize {
    let from_watcher = WATCHED_WORKTREES.load(Ordering::Relaxed).saturating_mul(2);
    ACTIVE_WORKTREES_HIGHWATER
        .load(Ordering::Relaxed)
        .max(from_watcher)
        .clamp(MIN_POOLED_REPOS, MAX_POOLED_REPOS_CAP)
}

/// Records the active watched worktree count so the pool scales up dynamically
/// (bounded within `[MIN_POOLED_REPOS, MAX_POOLED_REPOS_CAP]`).
pub(crate) fn note_active_worktrees(count: usize) {
    let target = count.clamp(MIN_POOLED_REPOS, MAX_POOLED_REPOS_CAP);
    ACTIVE_WORKTREES_HIGHWATER.fetch_max(target, Ordering::Relaxed);
}

/// Opens (or reuses a pooled) thread-local `gix::Repository` for `dir` after
/// enforcing repository trust and host-load admission.
///
/// Returns `Err` when trust or host-load admission refuses the read, `Ok(None)`
/// when `gix` cannot open `dir` or the repository uses reftables (so callers
/// fall back to `git_cli`), and `Ok(Some(repo))` on success.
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
            entry.common_dir.join("reftable").exists()
                || ConfigStamp::capture(&entry.common_dir, &entry.git_dir) != entry.config_stamp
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
    if common_dir.join("reftable").exists() {
        return Ok(None);
    }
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
/// `common_dir` (the main checkout and all linked worktrees). Accepts either a
/// worktree checkout path or a git `common_dir`.
pub(crate) fn evict_repository_family(common_dir: &Path) {
    let target = canonical_key(common_dir);
    let resolved_common = crate::repository_trust::git_directories(&target)
        .ok()
        .map(|(_, common)| canonical_key(&common));
    let mut state = pool().lock().unwrap_or_else(PoisonError::into_inner);
    state.entries.retain(|key, entry| {
        if key == &target || entry.common_dir == target {
            return false;
        }
        if let Some(common) = &resolved_common {
            if &entry.common_dir == common {
                return false;
            }
        }
        true
    });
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

/// Evicts all pooled repository handles and shrinks the backing map.
pub(crate) fn evict_all() -> usize {
    let mut state = pool().lock().unwrap_or_else(PoisonError::into_inner);
    let evicted = state.entries.len();
    if evicted > 0 {
        state.entries.clear();
        state.entries.shrink_to_fit();
    }
    evicted
}

/// Releases idle pooled repository handles during hibernation / idle trim.
pub(crate) fn trim_idle() -> usize {
    evict_all()
}

fn has_history_alterations(repo: &gix::Repository) -> bool {
    let common = repo.common_dir();
    if common.join("shallow").exists() || common.join("info").join("grafts").exists() {
        return true;
    }
    std::fs::read_dir(common.join("refs").join("replace"))
        .is_ok_and(|mut entries| entries.next().is_some())
}

fn resolve_rev_oid(repo: &gix::Repository, rev: &str) -> Option<gix::ObjectId> {
    if let Ok(oid) = gix::ObjectId::from_hex(rev.as_bytes()) {
        return Some(oid);
    }
    if rev == "HEAD" {
        return repo.head_id().ok().map(|id| id.detach());
    }
    let mut reference = repo.try_find_reference(rev).ok()??;
    reference.peel_to_id().ok().map(|id| id.detach())
}

/// In-process equivalent of `git merge-base --is-ancestor <ancestor> <descendant>`
/// when both arguments resolve to commit object IDs and the repository has no
/// shallow/graft/replace alterations.
///
/// Returns `Ok(None)` when either argument cannot be resolved, history is altered,
/// or the walk exceeds [`MAX_AHEAD_BEHIND_WALK`], so the caller falls back to `git_cli`.
pub(crate) fn is_ancestor(
    repo_path: &Path,
    ancestor_rev: &str,
    descendant_rev: &str,
) -> Result<Option<bool>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("merge-base") {
        return Ok(None);
    }
    let Some(repo) = open_repo(repo_path, "gix merge-base")? else {
        return Ok(None);
    };
    if has_history_alterations(&repo) {
        return Ok(None);
    }
    let Some(ancestor) = resolve_rev_oid(&repo, ancestor_rev) else {
        return Ok(None);
    };
    let Some(descendant) = resolve_rev_oid(&repo, descendant_rev) else {
        return Ok(None);
    };
    let mut cache = CommitGraphCache::default();
    if cache.parents_of(&repo, ancestor).is_none() || cache.parents_of(&repo, descendant).is_none()
    {
        return Ok(None);
    }
    if ancestor == descendant {
        return Ok(Some(true));
    }
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(descendant);
    queue.push_back(descendant);
    while let Some(current) = queue.pop_front() {
        let Some(parents) = cache.parents_of(&repo, current).map(|p| p.to_vec()) else {
            return Ok(None);
        };
        for parent in parents {
            if parent == ancestor {
                return Ok(Some(true));
            }
            if visited.insert(parent) {
                if visited.len() > MAX_AHEAD_BEHIND_WALK {
                    return Ok(None);
                }
                queue.push_back(parent);
            }
        }
    }
    Ok(Some(false))
}

/// In-process equivalent of `git rev-list --left-right --count <base>...<tip>`,
/// returning `(ahead, behind)` where `ahead` is commits reachable from `tip`
/// only and `behind` is commits reachable from `base` only.
pub(crate) fn ahead_behind_revs(
    repo_path: &Path,
    tip_rev: &str,
    base_rev: &str,
) -> Result<Option<(usize, usize)>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("rev-list") {
        return Ok(None);
    }
    let Some(repo) = open_repo(repo_path, "gix rev-list")? else {
        return Ok(None);
    };
    if has_history_alterations(&repo) {
        return Ok(None);
    }
    let Some(tip) = resolve_rev_oid(&repo, tip_rev) else {
        return Ok(None);
    };
    let Some(base) = resolve_rev_oid(&repo, base_rev) else {
        return Ok(None);
    };
    let mut cache = CommitGraphCache::default();
    Ok(ahead_behind(&repo, tip, base, &mut cache))
}

/// In-process equivalent of `git config --list -z` parsed into a last-value-wins
/// map keyed by lowercased `section[.subsection].key` (preserving subsection case).
pub(crate) fn config_snapshot(
    repo_path: &Path,
) -> Result<Option<HashMap<String, String>>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("config") {
        return Ok(None);
    }
    let Some(repo) = open_repo(repo_path, "gix config")? else {
        return Ok(None);
    };
    let snapshot = repo.config_snapshot();
    let file = snapshot.plumbing();
    let mut map = HashMap::new();
    for section in file.sections() {
        let header = section.header();
        let section_name = header.name().to_str_lossy().to_ascii_lowercase();
        let subsection = header
            .subsection_name()
            .map(|s| s.to_str_lossy().into_owned());
        let body = section.body();
        for key in body.value_names() {
            if let Some(opt_val) = body.value_implicit(&key) {
                let key_lower = key.to_ascii_lowercase();
                let full_key = match &subsection {
                    Some(sub) => format!("{section_name}.{sub}.{key_lower}"),
                    None => format!("{section_name}.{key_lower}"),
                };
                let val_str = opt_val
                    .map(|v| v.to_str_lossy().into_owned())
                    .unwrap_or_default();
                map.insert(full_key, val_str);
            }
        }
    }
    Ok(Some(map))
}

#[derive(Default)]
struct CommitGraphCache {
    parents: HashMap<gix::ObjectId, Vec<gix::ObjectId>>,
}

impl CommitGraphCache {
    fn parents_of(
        &mut self,
        repo: &gix::Repository,
        oid: gix::ObjectId,
    ) -> Option<&[gix::ObjectId]> {
        if let std::collections::hash_map::Entry::Vacant(e) = self.parents.entry(oid) {
            let obj = repo.find_object(oid).ok()?;
            let commit = obj.try_into_commit().ok()?;
            let ps: Vec<gix::ObjectId> = commit.parent_ids().map(|id| id.detach()).collect();
            e.insert(ps);
        }
        self.parents.get(&oid).map(Vec::as_slice)
    }
}

fn ahead_behind(
    repo: &gix::Repository,
    tip: gix::ObjectId,
    base: gix::ObjectId,
    cache: &mut CommitGraphCache,
) -> Option<(usize, usize)> {
    if tip == base {
        cache.parents_of(repo, tip)?;
        return Some((0, 0));
    }

    let tip_ancestors = collect_ancestors(repo, tip, cache)?;
    let base_ancestors = collect_ancestors(repo, base, cache)?;

    let ahead = tip_ancestors
        .iter()
        .filter(|oid| !base_ancestors.contains(*oid))
        .count();
    let behind = base_ancestors
        .iter()
        .filter(|oid| !tip_ancestors.contains(*oid))
        .count();
    Some((ahead, behind))
}

fn collect_ancestors(
    repo: &gix::Repository,
    start: gix::ObjectId,
    cache: &mut CommitGraphCache,
) -> Option<HashSet<gix::ObjectId>> {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(start);
    queue.push_back(start);

    while let Some(current) = queue.pop_front() {
        let parents = cache.parents_of(repo, current)?.to_vec();
        for parent in parents {
            if visited.insert(parent) {
                if visited.len() > MAX_AHEAD_BEHIND_WALK {
                    return None;
                }
                queue.push_back(parent);
            }
        }
    }
    Some(visited)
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
    ACTIVE_WORKTREES_HIGHWATER.store(MIN_POOLED_REPOS, Ordering::Relaxed);
    WATCHED_WORKTREES.store(0, Ordering::Relaxed);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{git_in, git_stdout, write};

    #[test]
    fn dynamic_capacity_scales_with_watched_worktrees_within_bounds() {
        let prev_watched = WATCHED_WORKTREES.load(Ordering::Relaxed);
        let prev_high = ACTIVE_WORKTREES_HIGHWATER.load(Ordering::Relaxed);
        ACTIVE_WORKTREES_HIGHWATER.store(MIN_POOLED_REPOS, Ordering::Relaxed);

        set_active_worktrees(0);
        assert_eq!(effective_capacity(), MIN_POOLED_REPOS);
        set_active_worktrees(90);
        assert_eq!(effective_capacity(), 180);
        set_active_worktrees(500);
        assert_eq!(effective_capacity(), MAX_POOLED_REPOS_CAP);

        WATCHED_WORKTREES.store(prev_watched, Ordering::Relaxed);
        ACTIVE_WORKTREES_HIGHWATER.store(prev_high, Ordering::Relaxed);
    }

    #[test]
    fn inprocess_ancestry_ahead_behind_and_config_snapshot_work_and_trim_idle_clears() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        git_in(&repo, &["config", "user.name", "Test User"]);
        git_in(&repo, &["config", "user.email", "test@example.com"]);
        write(&repo, "a.txt", "base\n");
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "-m", "base"]);
        let base_oid = git_stdout(&repo, &["rev-parse", "HEAD"]).trim().to_string();

        git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        write(&repo, "b.txt", "feat\n");
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "-m", "feat"]);
        let feat_oid = git_stdout(&repo, &["rev-parse", "HEAD"]).trim().to_string();

        assert_eq!(
            is_ancestor(&repo, &base_oid, &feat_oid).unwrap(),
            Some(true)
        );
        assert_eq!(
            is_ancestor(&repo, &feat_oid, &base_oid).unwrap(),
            Some(false)
        );
        assert_eq!(
            ahead_behind_revs(&repo, &feat_oid, &base_oid).unwrap(),
            Some((1, 0))
        );

        let cfg = config_snapshot(&repo).unwrap().expect("config snapshot");
        assert_eq!(cfg.get("user.name").map(String::as_str), Some("Test User"));

        assert!(contains_worktree(&repo));
        assert!(trim_idle() >= 1);
        assert!(!contains_worktree(&repo));
    }
}
