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

use std::cmp::Ordering as CmpOrdering;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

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

/// TTL for reusing global git config file stamps (`user_config_paths()`) across
/// pooled `open_repo` hits when the resolved path list is unchanged.
const GLOBAL_CONFIG_STAMP_TTL: Duration = Duration::from_secs(2);

static ACTIVE_WORKTREES_HIGHWATER: AtomicUsize = AtomicUsize::new(MIN_POOLED_REPOS);
static WATCHED_WORKTREES: AtomicUsize = AtomicUsize::new(0);
static POOL_HITS: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static GLOBAL_CONFIG_STAT_PASSES: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
type CaptureHook = std::sync::Arc<dyn Fn(&Path, &Path) + Send + Sync>;

#[cfg(test)]
fn config_stamp_capture_hook() -> &'static Mutex<Option<CaptureHook>> {
    static HOOK: OnceLock<Mutex<Option<CaptureHook>>> = OnceLock::new();
    HOOK.get_or_init(|| Mutex::new(None))
}

struct CachedGlobalConfigStamp {
    captured_at: Instant,
    paths: Vec<PathBuf>,
    entries: Arc<Vec<(PathBuf, Option<FileIdentity>)>>,
}

fn global_config_stamp_cache() -> &'static Mutex<Option<CachedGlobalConfigStamp>> {
    static CACHE: OnceLock<Mutex<Option<CachedGlobalConfigStamp>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn capture_global_config_stamp() -> Arc<Vec<(PathBuf, Option<FileIdentity>)>> {
    let paths = user_config_paths();
    {
        let cache = global_config_stamp_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(cached) = cache.as_ref() {
            if cached.captured_at.elapsed() < GLOBAL_CONFIG_STAMP_TTL && cached.paths == paths {
                return Arc::clone(&cached.entries);
            }
        }
    }

    #[cfg(test)]
    GLOBAL_CONFIG_STAT_PASSES.fetch_add(1, Ordering::Relaxed);

    let entries = Arc::new(
        paths
            .iter()
            .map(|file| (file.clone(), FileIdentity::at(file)))
            .collect::<Vec<_>>(),
    );
    let mut cache = global_config_stamp_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *cache = Some(CachedGlobalConfigStamp {
        captured_at: Instant::now(),
        paths,
        entries: Arc::clone(&entries),
    });
    entries
}

#[derive(Clone, Debug)]
struct ConfigStamp {
    repo_entries: [(PathBuf, Option<FileIdentity>); 3],
    global_entries: Arc<Vec<(PathBuf, Option<FileIdentity>)>>,
}

impl PartialEq for ConfigStamp {
    fn eq(&self, other: &Self) -> bool {
        self.repo_entries == other.repo_entries
            && (Arc::ptr_eq(&self.global_entries, &other.global_entries)
                || self.global_entries == other.global_entries)
    }
}

impl Eq for ConfigStamp {}

impl ConfigStamp {
    fn capture(common_dir: &Path, git_dir: &Path) -> Self {
        #[cfg(test)]
        {
            // Called with the lock released: a hook may block, and other tests capture too.
            let hook = config_stamp_capture_hook()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(hook) = hook {
                hook(common_dir, git_dir);
            }
        }
        let repo_entries = [
            common_dir.join("config"),
            git_dir.join("config.worktree"),
            common_dir.join("objects").join("info").join("alternates"),
        ]
        .map(|file| {
            let id = FileIdentity::at(&file);
            (file, id)
        });
        let global_entries = capture_global_config_stamp();
        Self {
            repo_entries,
            global_entries,
        }
    }
}

struct PooledRepo {
    repo: gix::ThreadSafeRepository,
    common_dir: PathBuf,
    git_dir: PathBuf,
    config_stamp: ConfigStamp,
    last_used_seq: u64,
    generation: u64,
}

#[derive(Default)]
struct PoolState {
    entries: HashMap<PathBuf, PooledRepo>,
    seq: u64,
    next_generation: u64,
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

/// A pool and its hit count for one test thread (see [`own_pool_for_test`]).
#[cfg(test)]
#[derive(Default)]
struct OwnPool {
    state: Mutex<PoolState>,
    hits: AtomicU64,
}

#[cfg(test)]
thread_local! {
    static OWN_POOL: std::cell::Cell<Option<&'static OwnPool>> =
        const { std::cell::Cell::new(None) };
}

/// Puts the calling thread back on the shared pool when dropped.
#[cfg(test)]
pub(crate) struct OwnPoolGuard(());

#[cfg(test)]
impl Drop for OwnPoolGuard {
    fn drop(&mut self) {
        OWN_POOL.set(None);
    }
}

/// Gives the calling thread an empty pool of its own until the guard is
/// dropped, for a test that counts evictions: the other tests of the process
/// open repositories through the shared one. Threads it starts do not get it.
#[cfg(test)]
pub(crate) fn own_pool_for_test() -> OwnPoolGuard {
    OWN_POOL.set(Some(Box::leak(Box::default())));
    OwnPoolGuard(())
}

fn pool() -> &'static Mutex<PoolState> {
    #[cfg(test)]
    if let Some(own) = OWN_POOL.get() {
        return &own.state;
    }
    static POOL: OnceLock<Mutex<PoolState>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(PoolState::default()))
}

/// The hit count that goes with [`pool`].
fn pool_hits() -> &'static AtomicU64 {
    #[cfg(test)]
    if let Some(own) = OWN_POOL.get() {
        return &own.hits;
    }
    &POOL_HITS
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
    let candidate = {
        let mut state = pool().lock().unwrap_or_else(PoisonError::into_inner);
        if state.entries.contains_key(&key) {
            state.seq = state.seq.wrapping_add(1);
            let next_seq = state.seq;
            state.entries.get_mut(&key).map(|entry| {
                entry.last_used_seq = next_seq;
                (
                    entry.generation,
                    entry.repo.clone(),
                    entry.common_dir.clone(),
                    entry.git_dir.clone(),
                    entry.config_stamp.clone(),
                )
            })
        } else {
            None
        }
    };

    if let Some((generation, repo, common_dir, git_dir, config_stamp)) = candidate {
        let is_reftable = common_dir.join("reftable").exists();
        let stale = is_reftable || ConfigStamp::capture(&common_dir, &git_dir) != config_stamp;
        if !stale {
            pool_hits().fetch_add(1, Ordering::Relaxed);
            return Ok(Some(repo.to_thread_local()));
        }
        let mut state = pool().lock().unwrap_or_else(PoisonError::into_inner);
        if state
            .entries
            .get(&key)
            .is_some_and(|entry| entry.generation == generation)
        {
            state.entries.remove(&key);
        }
        if is_reftable {
            return Ok(None);
        }
    }

    let Ok(repo) = gix::open_opts(dir, open_options()) else {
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
    state.next_generation = state.next_generation.wrapping_add(1);
    let generation = state.next_generation;
    state.entries.insert(
        key,
        PooledRepo {
            repo: sync_repo,
            common_dir,
            git_dir,
            config_stamp,
            last_used_seq: next_seq,
            generation,
        },
    );
    Ok(Some(local))
}

/// How a repository is opened in this process: with the configuration a git
/// child of ours would read, so the two cannot answer differently. A child is
/// started without the `GIT_*` names that name a configuration, a directory or
/// an object store (`pin_git_environment`), so none of them counts here either.
fn open_options() -> gix::open::Options {
    let mut permissions = gix::open::Permissions::default();
    permissions.env.git_prefix = gix::sec::Permission::Deny;
    permissions.env.objects = gix::sec::Permission::Deny;
    permissions.config.env = false;
    // The one name of this kind a child does keep.
    permissions.config.system = !std::env::var("GIT_CONFIG_NOSYSTEM").is_ok_and(|value| {
        let value = value.to_ascii_lowercase();
        !matches!(value.as_str(), "" | "0" | "false" | "no" | "off")
    });
    gix::open::Options::default().permissions(permissions)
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

/// [`open_repo`] for a caller that walks history or reads objects by name:
/// `Ok(None)` as well when the repository has replace refs, grafts or a shallow
/// boundary, where git and this process would read different things.
pub(crate) fn open_unaltered_repo(
    dir: &Path,
    admission_label: &str,
) -> Result<Option<gix::Repository>, CommandError> {
    let mut repo = open_repo(dir, admission_label)?.filter(|repo| !has_history_alterations(repo));
    if let Some(repo) = &mut repo {
        repo.object_cache_size_if_unset(32 << 20);
    }
    Ok(repo)
}

fn has_history_alterations(repo: &gix::Repository) -> bool {
    let common = repo.common_dir();
    if common.join("shallow").exists() || common.join("info").join("grafts").exists() {
        return true;
    }
    has_replacements(repo)
}

/// Whether some object is replaced by another, by a loose or a packed ref. When the
/// refs cannot be read, one may be.
pub(crate) fn has_replacements(repo: &gix::Repository) -> bool {
    let Ok(references) = repo.references() else {
        return true;
    };
    let found = references.prefixed("refs/replace/");
    found.map_or(true, |mut found| found.next().is_some())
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

/// In-process equivalent of reading commit objects with `git cat-file --batch`:
/// the raw bytes of each id in `oids` that names a commit, keyed by the id as
/// given. An id that is malformed, missing or not a commit is left out, and
/// reading stops once `budget` bytes are held.
///
/// Returns `Ok(None)` when `gix` cannot open the repository or the repository
/// has replace refs, grafts or a shallow boundary (`cat-file` honours replace
/// refs), so the caller falls back to `git_cli`.
pub(crate) fn read_commit_objects(
    repo_path: &Path,
    oids: &[String],
    budget: usize,
) -> Result<Option<HashMap<String, Vec<u8>>>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("cat-file") {
        return Ok(None);
    }
    let Some(repo) = open_repo(repo_path, "gix cat-file")? else {
        return Ok(None);
    };
    if has_history_alterations(&repo) {
        return Ok(None);
    }
    let mut objects = HashMap::with_capacity(oids.len());
    let mut held = 0usize;
    for oid in oids {
        let Ok(id) = gix::ObjectId::from_hex(oid.as_bytes()) else {
            continue;
        };
        let Ok(object) = repo.find_object(id) else {
            continue;
        };
        if object.kind != gix::object::Kind::Commit {
            continue;
        }
        held = held.saturating_add(object.data.len());
        if held > budget {
            break;
        }
        objects.insert(oid.clone(), object.data.to_vec());
    }
    Ok(Some(objects))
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
/// only and `behind` is commits reachable from `base` only. A caller that has
/// gone is refused, so a pass over many tips stops as it did on git children.
pub(crate) fn ahead_behind_revs(
    repo_path: &Path,
    tip_rev: &str,
    base_rev: &str,
) -> Result<Option<(usize, usize)>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("rev-list") {
        return Ok(None);
    }
    crate::engine::process::read_cancel::check()?;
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
    let counts = ahead_behind(&repo, tip, base, &mut cache);
    #[cfg(test)]
    if counts.is_some() {
        use crate::engine::worktree::read_log;
        read_log::record(
            read_log::Kind::AheadBehind,
            repo_path,
            read_log::Route::InProcess,
        );
    }
    Ok(counts)
}

/// Returns the subset of `tips` that can reach at least one commit in `targets`
/// without traversing through `stop_rev` (matching `git rev-list <stop>..<tip>`).
///
/// Returns `Ok(None)` when `gix` cannot open the repo, history has alterations,
/// any OID cannot be resolved, or the walk exceeds [`MAX_AHEAD_BEHIND_WALK`], so
/// callers can fall back to `git_cli`.
pub(crate) fn reachable_targets_from_tips(
    repo_path: &Path,
    tips: &[&str],
    stop_rev: &str,
    targets: &[&str],
) -> Result<Option<HashSet<String>>, CommandError> {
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
    let Some(stop_oid) = resolve_rev_oid(&repo, stop_rev) else {
        return Ok(None);
    };
    let mut target_oids: HashSet<gix::ObjectId> = HashSet::with_capacity(targets.len());
    for target in targets {
        let Some(oid) = resolve_rev_oid(&repo, target) else {
            return Ok(None);
        };
        target_oids.insert(oid);
    }
    if target_oids.is_empty() {
        return Ok(Some(HashSet::new()));
    }

    let mut cache = CommitGraphCache::default();
    let Some(stop_ancestors) = collect_ancestors(&repo, stop_oid, &mut cache) else {
        return Ok(None);
    };

    let mut matched = HashSet::new();
    for &tip_rev in tips {
        let Some(tip_oid) = resolve_rev_oid(&repo, tip_rev) else {
            return Ok(None);
        };
        if stop_ancestors.contains(&tip_oid) {
            continue;
        }
        if target_oids.contains(&tip_oid) {
            matched.insert(tip_rev.to_string());
            continue;
        }
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        visited.insert(tip_oid);
        queue.push_back(tip_oid);
        let mut found = false;
        while let Some(current) = queue.pop_front() {
            let Some(parents) = cache.parents_of(&repo, current).map(|p| p.to_vec()) else {
                return Ok(None);
            };
            for parent in parents {
                if stop_ancestors.contains(&parent) {
                    continue;
                }
                if target_oids.contains(&parent) {
                    found = true;
                    break;
                }
                if visited.insert(parent) {
                    if visited.len() > MAX_AHEAD_BEHIND_WALK {
                        return Ok(None);
                    }
                    queue.push_back(parent);
                }
            }
            if found {
                break;
            }
        }
        if found {
            matched.insert(tip_rev.to_string());
        }
    }
    Ok(Some(matched))
}

/// Computes merge-bases of `here_rev` against each unique OID in `sibling_revs`
/// in process using a single shared [`CommitGraphCache`].
///
/// For each resolved sibling OID:
/// - `Some(Some(base_hex))` means `base_hex` is the unique maximal common ancestor.
/// - `Some(None)` means the histories are unrelated (no common ancestor).
/// - Omitted keys (for criss-cross merges with multiple maximal bases or walks
///   exceeding [`MAX_AHEAD_BEHIND_WALK`]) signal the caller to fall back to
///   `git merge-base` for that specific sibling only.
///
/// Returns `Ok(None)` when `gix` cannot open the repo, history is altered, or
/// `here_rev`'s ancestry walk exceeds [`MAX_AHEAD_BEHIND_WALK`].
pub(crate) fn merge_bases_against(
    repo_path: &Path,
    here_rev: &str,
    sibling_revs: &[&str],
) -> Result<Option<HashMap<String, Option<String>>>, CommandError> {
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
    let Some(here_oid) = resolve_rev_oid(&repo, here_rev) else {
        return Ok(None);
    };
    let mut cache = CommitGraphCache::default();
    let Some(here_ancestors) = collect_ancestors(&repo, here_oid, &mut cache) else {
        return Ok(None);
    };

    let mut out: HashMap<String, Option<String>> = HashMap::with_capacity(sibling_revs.len());
    for &sib_rev in sibling_revs {
        if out.contains_key(sib_rev) {
            continue;
        }
        let Some(sib_oid) = resolve_rev_oid(&repo, sib_rev) else {
            continue;
        };
        if sib_oid == here_oid || here_ancestors.contains(&sib_oid) {
            out.insert(sib_rev.to_string(), Some(sib_oid.to_hex().to_string()));
            continue;
        }
        let Some(sib_ancestors) = collect_ancestors(&repo, sib_oid, &mut cache) else {
            continue;
        };
        if sib_ancestors.contains(&here_oid) {
            out.insert(sib_rev.to_string(), Some(here_oid.to_hex().to_string()));
            continue;
        }
        let common: HashSet<gix::ObjectId> = sib_ancestors
            .iter()
            .copied()
            .filter(|oid| here_ancestors.contains(oid))
            .collect();
        if common.is_empty() {
            out.insert(sib_rev.to_string(), None);
            continue;
        }
        let mut non_maximal: HashSet<gix::ObjectId> = HashSet::new();
        let mut ok = true;
        for &oid in &common {
            let Some(parents) = cache.parents_of(&repo, oid) else {
                ok = false;
                break;
            };
            for &parent in parents {
                if common.contains(&parent) {
                    non_maximal.insert(parent);
                }
            }
        }
        if !ok {
            continue;
        }
        let mut maximal = common
            .iter()
            .copied()
            .filter(|oid| !non_maximal.contains(oid));
        let first = maximal.next();
        let second = maximal.next();
        if let (Some(base), None) = (first, second) {
            out.insert(sib_rev.to_string(), Some(base.to_hex().to_string()));
        }
    }
    Ok(Some(out))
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

/// Resolved `HEAD` state for fleet commit probes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FleetHeadState {
    /// Repository has an unborn `HEAD` (no commits yet).
    Unborn,
    /// Repository `HEAD` resolves to a commit with its hex OID and committer timestamp.
    Commit { oid: String, tip_epoch: i64 },
}

/// Raw reachable commit metadata collected in-process for fleet commit stats.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FleetCommitSample {
    /// Hex OID of `HEAD`, or `None` for an unborn (empty) repository.
    pub head_oid: Option<String>,
    /// Committer epoch of `HEAD` (`0` for an unborn repository).
    pub tip_epoch: i64,
    /// `(committer_epoch, author_email)` pairs collected from reachable commits.
    pub commits: Vec<(i64, String)>,
    /// True when more than `max_commits` reachable commits exist and the walk stopped early.
    pub truncated: bool,
}

#[derive(Eq, PartialEq)]
struct FleetWalkNode {
    committer_epoch: i64,
    seq: u64,
    author_email: String,
    parents: Vec<gix::ObjectId>,
}

impl Ord for FleetWalkNode {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        self.committer_epoch
            .cmp(&other.committer_epoch)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

impl PartialOrd for FleetWalkNode {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

fn decode_fleet_walk_node(
    repo: &gix::Repository,
    oid: gix::ObjectId,
    seq: u64,
) -> Option<FleetWalkNode> {
    let obj = repo.find_object(oid).ok()?;
    let commit = obj.try_into_commit().ok()?;
    let committer_epoch = commit.committer().ok()?.seconds();
    let author_email = commit
        .author()
        .ok()
        .map(|a| a.email.to_str_lossy().trim().to_string())
        .unwrap_or_default();
    let parents = commit.parent_ids().map(|id| id.detach()).collect();
    Some(FleetWalkNode {
        committer_epoch,
        seq,
        author_email,
        parents,
    })
}

/// Resolves `HEAD` state in-process for fleet commit probing and `last_commit_epoch`.
///
/// Returns `Ok(None)` when `gix` cannot open the repository, the repository uses
/// reftables or has shallow/graft/replace history alterations, or `HEAD` cannot
/// be peeled to a commit, so callers fall back to `git_cli`.
pub(crate) fn probe_fleet_head(repo_path: &Path) -> Result<Option<FleetHeadState>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("log") {
        return Ok(None);
    }
    let Some(repo) = open_unaltered_repo(repo_path, "gix fleet head")? else {
        return Ok(None);
    };
    let Ok(mut head) = repo.head() else {
        return Ok(None);
    };
    if head.is_unborn() {
        return Ok(Some(FleetHeadState::Unborn));
    }
    let Ok(commit) = head.peel_to_commit() else {
        return Ok(None);
    };
    let Ok(committer) = commit.committer() else {
        return Ok(None);
    };
    Ok(Some(FleetHeadState::Commit {
        oid: commit.id().to_hex().to_string(),
        tip_epoch: committer.seconds(),
    }))
}

/// Walks up to `max_commits + 1` commits reachable from `HEAD` in-process,
/// collecting `(committer_epoch, author_email)` pairs and `HEAD`'s tip timestamp.
///
/// Unborn `HEAD` repositories return an empty sample directly without spawning
/// `git rev-parse --verify HEAD`. Repositories with reftables, shallow clones,
/// grafts, replace refs, or unreadable commit objects return `Ok(None)` so
/// callers fall back to `git_cli`.
pub(crate) fn probe_fleet_commits(
    repo_path: &Path,
    max_commits: usize,
) -> Result<Option<FleetCommitSample>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("log") {
        return Ok(None);
    }
    let Some(repo) = open_unaltered_repo(repo_path, "gix fleet log")? else {
        return Ok(None);
    };
    let Ok(mut head) = repo.head() else {
        return Ok(None);
    };
    if head.is_unborn() {
        return Ok(Some(FleetCommitSample {
            head_oid: None,
            tip_epoch: 0,
            commits: Vec::new(),
            truncated: false,
        }));
    }
    let Ok(head_commit) = head.peel_to_commit() else {
        return Ok(None);
    };
    let head_id = head_commit.id().detach();
    let head_oid = head_id.to_hex().to_string();

    let Some(head_node) = decode_fleet_walk_node(&repo, head_id, 0) else {
        return Ok(None);
    };
    let tip_epoch = head_node.committer_epoch;

    let mut visited = HashSet::new();
    let mut heap = BinaryHeap::new();
    let mut next_seq = 1u64;
    visited.insert(head_id);
    heap.push(head_node);

    let mut commits = Vec::new();
    let mut truncated = false;
    while let Some(node) = heap.pop() {
        commits.push((node.committer_epoch, node.author_email));
        if commits.len() > max_commits {
            truncated = true;
            break;
        }
        for parent in node.parents {
            if visited.insert(parent) {
                let Some(parent_node) = decode_fleet_walk_node(&repo, parent, next_seq) else {
                    return Ok(None);
                };
                next_seq = next_seq.wrapping_add(1);
                heap.push(parent_node);
            }
        }
    }

    Ok(Some(FleetCommitSample {
        head_oid: Some(head_oid),
        tip_epoch,
        commits,
        truncated,
    }))
}

#[cfg(test)]
pub(crate) fn pool_stats() -> GixPoolStats {
    let state = pool().lock().unwrap_or_else(PoisonError::into_inner);
    GixPoolStats {
        len: state.entries.len(),
        capacity: effective_capacity(),
        hits: pool_hits().load(Ordering::Relaxed),
        misses: state.misses,
        evictions: state.evictions,
    }
}

#[cfg(test)]
pub(crate) fn reset_for_tests() {
    let mut state = pool().lock().unwrap_or_else(PoisonError::into_inner);
    state.entries.clear();
    state.seq = 0;
    state.next_generation = 0;
    state.misses = 0;
    state.evictions = 0;
    drop(state);
    *global_config_stamp_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
    GLOBAL_CONFIG_STAT_PASSES.store(0, Ordering::Relaxed);
    pool_hits().store(0, Ordering::Relaxed);
    ACTIVE_WORKTREES_HIGHWATER.store(MIN_POOLED_REPOS, Ordering::Relaxed);
    WATCHED_WORKTREES.store(0, Ordering::Relaxed);
}

#[cfg(test)]
fn global_config_stat_passes() -> u64 {
    GLOBAL_CONFIG_STAT_PASSES.load(Ordering::Relaxed)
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

    /// `git worktree add --relative-paths` leaves the repository at format
    /// version 1 with `extensions.relativeWorktrees` set and relative links in
    /// the worktree. gix opens it from both checkouts, so such a repository
    /// keeps the in-process reads. Written by hand, so any git runs this.
    #[test]
    fn a_repository_with_relative_worktrees_opens_from_every_checkout() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("canonical");
        let (repo, linked) = (root.join("repo"), root.join("linked"));
        std::fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        git_in(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "lane",
                linked.to_str().unwrap(),
            ],
        );
        let head = git_stdout(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        crate::test_support::trust_repo(&repo);
        std::fs::write(
            linked.join(".git"),
            "gitdir: ../repo/.git/worktrees/linked\n",
        )
        .unwrap();
        std::fs::write(
            repo.join(".git/worktrees/linked/gitdir"),
            "../../../../linked/.git\n",
        )
        .unwrap();
        let config = repo.join(".git/config");
        let v0 = std::fs::read_to_string(&config).unwrap();
        assert!(v0.contains("repositoryformatversion = 0"), "{v0}");
        let extension = "[extensions]\n\trelativeWorktrees = true\n";
        let v1 = v0.replace("repositoryformatversion = 0", "repositoryformatversion = 1");
        std::fs::write(&config, format!("{v1}{extension}")).unwrap();

        for checkout in [&repo, &linked] {
            let opened = open_repo(checkout, "test relative worktrees")
                .expect("admitted")
                .unwrap_or_else(|| panic!("gix did not open {}", checkout.display()));
            assert_eq!(opened.head_id().expect("HEAD").to_string(), head);
            assert_eq!(
                opened.workdir().and_then(|dir| dir.canonicalize().ok()),
                Some(checkout.clone())
            );
            let snapshot = opened.config_snapshot();
            assert_eq!(snapshot.boolean("extensions.relativeWorktrees"), Some(true));
            assert_eq!(snapshot.integer("core.repositoryformatversion"), Some(1));
        }

        // The control: gix does read the pair. The extension without format
        // version 1 is refused, and the caller falls back to git.
        std::fs::write(&config, format!("{v0}{extension}")).unwrap();
        assert!(open_repo(&repo, "test control")
            .expect("admitted")
            .is_none());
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

    /// A configuration the environment names reaches neither git nor the reads
    /// made in this process; the person's own `~/.gitconfig` reaches both.
    #[test]
    fn a_configuration_named_by_the_environment_is_not_read_here_either() {
        use crate::test_support::env::{bind_env, env_serial, write_git_config};
        let serial = env_serial();
        reset_for_tests();
        let home = tempfile::tempdir().expect("tempdir");
        let repo = home.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(&repo);
        let named = home.path().join("named.gitconfig");
        write_git_config(&named, "[probe]\n\tnamed = yes\n").unwrap();
        write_git_config(&home.path().join(".gitconfig"), "[probe]\n\tmine = yes\n").unwrap();
        let _env = bind_env(&serial)
            .set("HOME", home.path())
            .set("GIT_CONFIG_GLOBAL", &named)
            .set("GIT_CONFIG_COUNT", "1")
            .set("GIT_CONFIG_KEY_0", "probe.counted")
            .set("GIT_CONFIG_VALUE_0", "yes");
        let here = config_snapshot(&repo).unwrap().expect("opened in process");
        let child = crate::engine::git_reader::config_snapshot_fresh(&repo).unwrap();
        for (config, from) in [(&here, "in process"), (&child, "git")] {
            assert_eq!(
                config.get("probe.mine").map(String::as_str),
                Some("yes"),
                "{from}"
            );
            assert_eq!(config.get("probe.named"), None, "{from}");
            assert_eq!(config.get("probe.counted"), None, "{from}");
        }
        reset_for_tests();
    }

    /// With `extensions.worktreeConfig` the main checkout has a
    /// `config.worktree` too, and an edit to it must reach a pooled repository.
    #[test]
    fn an_edit_to_the_main_checkouts_config_worktree_is_seen() {
        // Shared with the test that installs a capture hook.
        let _guard = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        git_in(&repo, &["config", "extensions.worktreeConfig", "true"]);
        let name = |value: &str| {
            git_in(&repo, &["config", "--worktree", "user.name", value]);
            let config = config_snapshot(&repo).unwrap().expect("config snapshot");
            config.get("user.name").cloned()
        };
        assert_eq!(name("Before").as_deref(), Some("Before"));
        assert!(contains_worktree(&repo));
        assert_eq!(name("After").as_deref(), Some("After"));
    }

    #[test]
    fn open_repo_does_not_hold_pool_mutex_during_config_stamp_capture_and_invalidates() {
        use std::sync::{mpsc, Arc};

        let _guard = crate::test_support::env::env_serial();
        // Tests beside this one lock and empty the shared pool, and a failure below would leave
        // the paused thread waiting.
        let _own_pool = own_pool_for_test();
        let own_pool = OWN_POOL.get();

        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        git_in(&repo, &["config", "user.name", "Before"]);
        git_in(&repo, &["config", "user.email", "test@example.com"]);
        write(&repo, "a.txt", "base\n");
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "-m", "base"]);

        // Prime the pool so the next open_repo takes the cache-hit validation path.
        let first = open_repo(&repo, "test prime")
            .expect("prime")
            .expect("repo");
        drop(first);
        assert!(contains_worktree(&repo));

        // A failure on either thread must not leave the other waiting: this one waits for a
        // limited time, and the paused one goes on when `release` is dropped.
        let (entered_hook, entered) = mpsc::channel();
        let (release, paused) = mpsc::channel::<()>();
        let paused = Mutex::new(paused);
        let hook_fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hook_fired_clone = Arc::clone(&hook_fired);
        // Every test's captures reach this hook, so it answers for this repository only.
        let hooked = canonical_key(&repo.join(".git"));

        *config_stamp_capture_hook()
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(move |common, _git| {
            if common == hooked && !hook_fired_clone.swap(true, Ordering::SeqCst) {
                assert!(
                    pool().try_lock().is_ok(),
                    "pool mutex must not be held during ConfigStamp::capture"
                );
                let _ = entered_hook.send(());
                let _ = paused.lock().unwrap_or_else(PoisonError::into_inner).recv();
            }
        }));

        let repo_thread = repo.clone();
        let handle = std::thread::spawn(move || {
            OWN_POOL.set(own_pool);
            open_repo(&repo_thread, "test hit")
        });

        // Wait until thread 1 is paused inside ConfigStamp::capture, then verify
        // another thread can acquire the pool mutex without blocking.
        entered
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("the other thread reaches ConfigStamp::capture");
        assert!(
            pool().try_lock().is_ok(),
            "pool mutex remained locked while another thread ran ConfigStamp::capture"
        );
        assert!(contains_worktree(&repo));
        drop(release);

        let second = handle.join().expect("join").expect("open_repo");
        assert!(second.is_some());

        // Clear the hook before testing invalidation.
        *config_stamp_capture_hook()
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;

        // Mutating .git/config must invalidate the cached entry and pick up the new value.
        let before_misses = pool_stats().misses;
        git_in(&repo, &["config", "user.name", "After"]);
        let cfg = config_snapshot(&repo).expect("cfg").expect("some");
        assert_eq!(cfg.get("user.name").map(String::as_str), Some("After"));
        assert!(
            pool_stats().misses > before_misses,
            "config edit should have invalidated the cached pool entry"
        );

        // Creating a reftable directory must evict the cached entry and return Ok(None).
        let reftable_dir = repo.join(".git").join("reftable");
        std::fs::create_dir_all(&reftable_dir).unwrap();
        let after_reftable = open_repo(&repo, "test reftable").expect("reftable");
        assert!(
            after_reftable.is_none(),
            "reftable repository must fall back to git_cli"
        );
        assert!(
            !contains_worktree(&repo),
            "reftable invalidation must evict the stale entry"
        );
    }

    #[test]
    fn global_config_stamp_ttl_throttles_stats_without_delaying_repo_invalidation() {
        use crate::test_support::env::{bind_env, env_serial, write_git_config};

        let serial = env_serial();
        reset_for_tests();

        let tmp = tempfile::tempdir().expect("tempdir");
        let home_a = tmp.path().join("home-a");
        let home_b = tmp.path().join("home-b");
        std::fs::create_dir_all(&home_a).unwrap();
        std::fs::create_dir_all(&home_b).unwrap();
        write_git_config(&home_a.join(".gitconfig"), "[user]\n\tname = Home A\n").unwrap();
        write_git_config(&home_b.join(".gitconfig"), "[user]\n\tname = Home B\n").unwrap();

        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        git_in(&repo, &["config", "user.name", "Local Before"]);
        git_in(&repo, &["config", "user.email", "test@example.com"]);
        write(&repo, "a.txt", "base\n");
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "-m", "base"]);

        {
            let _env = bind_env(&serial).set("HOME", &home_a);

            // First open misses and captures global config once.
            assert!(open_repo(&repo, "test ttl prime").unwrap().is_some());
            assert_eq!(global_config_stat_passes(), 1);

            // Repeated hits within 2 seconds reuse the cached global stamp.
            assert!(open_repo(&repo, "test ttl hit 1").unwrap().is_some());
            assert!(open_repo(&repo, "test ttl hit 2").unwrap().is_some());
            assert_eq!(
                global_config_stat_passes(),
                1,
                "global config paths should not be re-statted within the 2s TTL"
            );

            // Repo-local .git/config edits still invalidate immediately.
            git_in(&repo, &["config", "user.name", "Local After"]);
            let cfg = config_snapshot(&repo).unwrap().expect("config snapshot");
            assert_eq!(
                cfg.get("user.name").map(String::as_str),
                Some("Local After")
            );
            assert_eq!(
                global_config_stat_passes(),
                1,
                "repo-local invalidation still reuses the warm global config stamp"
            );
        }

        // Changing HOME changes user_config_paths(), which immediately triggers a fresh stat.
        {
            let _env = bind_env(&serial).set("HOME", &home_b);
            assert!(open_repo(&repo, "test ttl home b").unwrap().is_some());
            assert_eq!(
                global_config_stat_passes(),
                2,
                "resolved user_config_paths() change must bypass the cached global stamp"
            );
        }

        // Reftable creation still evicts immediately even while the global stamp is warm.
        std::fs::create_dir_all(repo.join(".git").join("reftable")).unwrap();
        assert!(open_repo(&repo, "test ttl reftable").unwrap().is_none());
        assert!(!contains_worktree(&repo));
        reset_for_tests();
    }

    #[test]
    fn probe_fleet_commits_handles_unborn_history_truncation_and_alterations() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);

        // Empty (unborn HEAD) repository returns empty sample directly.
        assert_eq!(
            probe_fleet_head(&repo).unwrap(),
            Some(FleetHeadState::Unborn)
        );
        let unborn = probe_fleet_commits(&repo, 10).unwrap().expect("unborn");
        assert_eq!(unborn.head_oid, None);
        assert_eq!(unborn.tip_epoch, 0);
        assert!(unborn.commits.is_empty());
        assert!(!unborn.truncated);

        // `git_in` names its own identity on the command line, over any the
        // repository configures, so the author is named on the commit. The
        // committer stays `git_in`'s: the sample must hold the author.
        for i in 1..=3 {
            write(&repo, &format!("f{i}.txt"), &format!("{i}\n"));
            git_in(&repo, &["add", "."]);
            git_in(
                &repo,
                &[
                    "commit",
                    "-q",
                    "--author=One <one@example.com>",
                    "-m",
                    &format!("c{i}"),
                ],
            );
        }
        let head = git_stdout(&repo, &["rev-parse", "HEAD"]).trim().to_string();

        let sample = probe_fleet_commits(&repo, 10).unwrap().expect("sample");
        assert_eq!(sample.head_oid.as_deref(), Some(head.as_str()));
        assert_eq!(sample.commits.len(), 3);
        assert!(!sample.truncated);
        assert!(sample.tip_epoch > 0);
        assert!(sample
            .commits
            .iter()
            .all(|(_, email)| email == "one@example.com"));

        // Truncation triggers when reachable commits exceed max_commits.
        let truncated = probe_fleet_commits(&repo, 2).unwrap().expect("truncated");
        assert!(truncated.truncated);
        assert_eq!(truncated.commits.len(), 3);

        // Shallow boundary causes fallback (`Ok(None)`).
        std::fs::write(repo.join(".git").join("shallow"), format!("{head}\n")).unwrap();
        assert!(probe_fleet_head(&repo).unwrap().is_none());
        assert!(probe_fleet_commits(&repo, 10).unwrap().is_none());
    }
}
