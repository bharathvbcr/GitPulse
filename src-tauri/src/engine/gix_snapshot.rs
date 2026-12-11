//! Unified in-process `gix` repository handle pool and typed ref-store snapshot.
//!
//! Active refreshes used to spawn dozens of `git` processes per cycle across
//! `git_reader.rs`, `worktree.rs`, and `graph/refs.rs` (`symbolic-ref`,
//! `for-each-ref`, `remote`, `worktree list`, `rev-parse`, `cat-file -s`),
//! with each view formatting and re-parsing overlapping ref text separately.
//!
//! This module replaces those hot read paths with:
//!
//! - A bounded [`gix::ThreadSafeRepository`] handle pool shared by snapshot
//!   reads, ODB blob lookups, commit-graph ahead/behind evaluation, and
//!   [`crate::engine::gix_status`]. Each pooled handle validates a lightweight
//!   config-file stamp before reuse so `.git/config` edits are seen at once.
//! - A coherent, typed [`RepoRefSnapshot`] keyed by repository path and
//!   [`crate::engine::ref_cache::Stamp`], honoring the exact same
//!   `RACY_WINDOW` (3 s) and `TTL` (60 s) freshness rules as `ref_cache`.
//!   Multiple views refreshing against the same ref-store stamp read the ref
//!   store once and never observe mismatched `HEAD` and branch states.
//! - Strict `repository_trust::require_git_safe` and
//!   `engine::process::check_in_process_admission` gating on every lookup and
//!   handle borrow, with immediate cache and handle eviction on trust
//!   revocation.
//! - Clean fallback (`Ok(None)`) to the existing `ref_cache` / `engine::git_cli`
//!   pipeline whenever a repository uses features `gix` declines (reftables,
//!   active replace refs, legacy `.git/remotes` or `.git/branches`, promisor /
//!   missing objects, unreadable refs, or exceeded traversal budgets).

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use gix::bstr::ByteSlice;
use gix::hash::ObjectId;
use gix::objs::Kind;

use crate::engine::process::{self, check_in_process_admission};
use crate::engine::ref_cache::{self, FileIdentity, Stamp, ALL_REFS, TTL};
use crate::engine::remotes;
use crate::engine::worktree::ParsedWorktree;
use crate::ipc_error::CommandError;

/// Maximum number of warm `gix::ThreadSafeRepository` handles kept in memory.
const MAX_POOLED_HANDLES: usize = 32;

/// Maximum number of cached [`RepoRefSnapshot`] entries kept at once.
const MAX_SNAPSHOT_ENTRIES: usize = 32;

/// Maximum aggregate estimated heap bytes kept across cached snapshots.
/// Bounded alongside `ref_cache::MAX_KEPT_BYTES` (32 MB).
const MAX_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;

/// Largest single snapshot eligible for caching; larger snapshots are built
/// on demand and not retained.
const MAX_SINGLE_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;

/// Hard ceiling on total refs scanned into one in-memory snapshot before
/// delegating back to the streaming `git_cli` pipeline.
const MAX_SNAPSHOT_REFS: usize = 50_000;

/// Default traversal visit budget when an on-disk commit-graph is available.
pub(crate) const COMMIT_GRAPH_VISIT_BUDGET: usize = 65_536;

/// Default traversal visit budget when walking commit objects directly from
/// the ODB (no commit-graph file present).
pub(crate) const ODB_VISIT_BUDGET: usize = 4_096;

/// Outcome of reading a blob via in-process ODB lookup.
#[derive(Debug)]
pub(crate) enum OdbBlobOutcome {
    /// Blob verified under the size cap and read completely in-process.
    Bytes(Vec<u8>),
    /// Object is missing, promisor-backed, or repository is unsupported; caller
    /// should fall back to `git cat-file`.
    Fallback,
}

/// Options controlling in-process ahead/behind commit-graph traversal.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct AheadBehindOptions {
    /// When true, return `Ok(None)` immediately if no commit-graph is enabled
    /// and present on disk.
    pub(crate) require_commit_graph: bool,
    /// Optional explicit visit budget; when `None`, uses
    /// [`COMMIT_GRAPH_VISIT_BUDGET`] with a commit-graph and
    /// [`ODB_VISIT_BUDGET`] without one.
    pub(crate) max_visits: Option<usize>,
}

/// Map from tip OID hex string to `(ahead, behind)` counts against a base commit.
pub(crate) type AheadBehindMap = HashMap<String, (usize, usize)>;

/// Resolved state of `HEAD` inside a [`RepoRefSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HeadSnapshot {
    /// `HEAD` points symbolically to `refs/heads/<name>`. `commit_id` is `None`
    /// only when the branch is unborn (empty repository).
    SymbolicBranch {
        name: String,
        commit_id: Option<String>,
    },
    /// `HEAD` points symbolically to a ref outside `refs/heads/`.
    SymbolicOther {
        target: String,
        commit_id: Option<String>,
    },
    /// `HEAD` is detached at `commit_id`.
    Detached { commit_id: String },
}

impl HeadSnapshot {
    /// Short local branch name when `HEAD` is on a local branch, `None` when
    /// detached, or an error when `HEAD` points to a non-branch symbolic ref.
    pub(crate) fn local_branch_name(&self) -> Result<Option<String>, CommandError> {
        match self {
            Self::SymbolicBranch { name, .. } => Ok(Some(name.clone())),
            Self::Detached { .. } => Ok(None),
            Self::SymbolicOther { target, .. } => {
                Err(format!("HEAD points at {target}, which is not a local branch").into())
            }
        }
    }

    /// Commit OID `HEAD` currently resolves to, or `None` when unborn.
    pub(crate) fn commit_id(&self) -> Option<&str> {
        match self {
            Self::SymbolicBranch { commit_id, .. } | Self::SymbolicOther { commit_id, .. } => {
                commit_id.as_deref()
            }
            Self::Detached { commit_id } => Some(commit_id.as_str()),
        }
    }
}

/// One local branch (`refs/heads/*`) captured in a [`RepoRefSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LocalBranchSnapshot {
    pub(crate) full_name: String,
    pub(crate) short_name: String,
    pub(crate) tip_oid: String,
    /// Full upstream ref name (e.g. `refs/remotes/origin/main` or `refs/heads/main`).
    pub(crate) upstream_ref: Option<String>,
    /// Short upstream display name matching `%(upstream:short)`.
    pub(crate) upstream_short: Option<String>,
    /// Tip OID of the upstream ref when it currently exists in the ref store.
    pub(crate) upstream_tip_oid: Option<String>,
    /// True when an upstream is configured and mapped, but the tracking ref
    /// does not exist in the ref store (`[gone]`).
    pub(crate) upstream_is_gone: bool,
    pub(crate) committer_timestamp: i64,
    pub(crate) author_name: String,
    pub(crate) subject: String,
}

/// One remote-tracking ref (`refs/remotes/*`) captured in a [`RepoRefSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemoteBranchSnapshot {
    pub(crate) full_name: String,
    pub(crate) short_name: String,
    pub(crate) remote_name: Option<String>,
    pub(crate) tip_oid: String,
    pub(crate) is_remote_head: bool,
    /// Full target ref when this remote ref is symbolic (e.g. `refs/remotes/origin/HEAD`).
    pub(crate) symref_target: Option<String>,
    pub(crate) committer_timestamp: i64,
    pub(crate) author_name: String,
    pub(crate) subject: String,
}

/// One tag (`refs/tags/*`) captured in a [`RepoRefSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TagSnapshot {
    pub(crate) full_name: String,
    pub(crate) short_name: String,
    pub(crate) object_id: String,
    /// Peeled commit OID (or `Some(object_id)` for a lightweight tag pointing
    /// directly to a commit). `None` for tags pointing to trees/blobs.
    pub(crate) peeled_commit_id: Option<String>,
    /// Unix timestamp matching `%(creatordate:unix)`.
    pub(crate) creatordate: i64,
    /// First line of the tag message (annotated) or commit message (lightweight).
    pub(crate) subject: String,
}

/// One ref outside `refs/heads/`, `refs/remotes/`, and `refs/tags/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OtherRefSnapshot {
    pub(crate) full_name: String,
    pub(crate) short_name: String,
    pub(crate) object_id: String,
    pub(crate) peeled_commit_id: Option<String>,
    pub(crate) creatordate: i64,
}

/// Coherent, typed in-process snapshot of a repository's ref store, `HEAD`,
/// configured remotes, and worktree entries for one ref-store stamp.
#[derive(Clone, Debug)]
pub(crate) struct RepoRefSnapshot {
    pub(crate) head: HeadSnapshot,
    pub(crate) local_branches: Vec<LocalBranchSnapshot>,
    pub(crate) remote_branches: Vec<RemoteBranchSnapshot>,
    pub(crate) tags: Vec<TagSnapshot>,
    pub(crate) other_refs: Vec<OtherRefSnapshot>,
    pub(crate) remotes: Vec<String>,
    pub(crate) has_legacy_remotes: bool,
    pub(crate) checkout_default_remote: Option<String>,
    pub(crate) branch_remotes: HashMap<String, String>,
    pub(crate) worktrees: Option<Vec<ParsedWorktree>>,
    pub(crate) approx_bytes: usize,
}

impl RepoRefSnapshot {
    /// Looks up a remote HEAD symbolic target (`refs/remotes/<remote>/HEAD`).
    pub(crate) fn remote_head_target(&self, remote: &str) -> Option<&str> {
        let full = format!("refs/remotes/{remote}/HEAD");
        self.remote_branches
            .iter()
            .find(|r| r.full_name == full)
            .and_then(|r| r.symref_target.as_deref())
    }

    /// Looks up the commit OID of a full ref name across local and remote branches.
    pub(crate) fn branch_tip_oid(&self, full_ref: &str) -> Option<&str> {
        if let Some(local) = self.local_branches.iter().find(|b| b.full_name == full_ref) {
            return Some(local.tip_oid.as_str());
        }
        if let Some(remote) = self
            .remote_branches
            .iter()
            .find(|b| b.full_name == full_ref)
        {
            return Some(remote.tip_oid.as_str());
        }
        None
    }

    /// Resolves the primary remote name using the same priority rules as
    /// `git_reader::default_remote_from`: `checkout.defaultRemote`, the current
    /// branch's configured upstream remote, a lone configured remote, else `"origin"`.
    /// Returns `None` when legacy `.git/remotes` or `.git/branches` exist so
    /// callers delegate to `git remote`.
    pub(crate) fn resolve_primary_remote(&self) -> Option<String> {
        if self.has_legacy_remotes {
            return None;
        }
        let is_configured =
            |name: &str| !name.is_empty() && name != "." && self.remotes.iter().any(|r| r == name);
        if let Some(named) = self.checkout_default_remote.as_deref() {
            let trimmed = named.trim();
            if is_configured(trimmed) {
                return Some(trimmed.to_string());
            }
        }
        if let HeadSnapshot::SymbolicBranch { name, .. } = &self.head {
            if !name.is_empty() {
                if let Some(upstream) = self.branch_remotes.get(name) {
                    let trimmed = upstream.trim();
                    if is_configured(trimmed) {
                        return Some(trimmed.to_string());
                    }
                }
            }
        }
        if let [only] = self.remotes.as_slice() {
            return Some(only.clone());
        }
        Some("origin".to_string())
    }

    /// Iterates all ref names (`refs/...`) known in this snapshot.
    pub(crate) fn all_ref_names(&self) -> impl Iterator<Item = &str> {
        self.local_branches
            .iter()
            .map(|r| r.full_name.as_str())
            .chain(self.remote_branches.iter().map(|r| r.full_name.as_str()))
            .chain(self.tags.iter().map(|r| r.full_name.as_str()))
            .chain(self.other_refs.iter().map(|r| r.full_name.as_str()))
    }

    fn estimate_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>();
        bytes += match &self.head {
            HeadSnapshot::SymbolicBranch { name, commit_id } => {
                name.len() + commit_id.as_ref().map_or(0, String::len)
            }
            HeadSnapshot::SymbolicOther { target, commit_id } => {
                target.len() + commit_id.as_ref().map_or(0, String::len)
            }
            HeadSnapshot::Detached { commit_id } => commit_id.len(),
        };
        for b in &self.local_branches {
            bytes += std::mem::size_of::<LocalBranchSnapshot>()
                + b.full_name.len()
                + b.short_name.len()
                + b.tip_oid.len()
                + b.upstream_ref.as_ref().map_or(0, String::len)
                + b.upstream_short.as_ref().map_or(0, String::len)
                + b.upstream_tip_oid.as_ref().map_or(0, String::len)
                + b.author_name.len()
                + b.subject.len();
        }
        for r in &self.remote_branches {
            bytes += std::mem::size_of::<RemoteBranchSnapshot>()
                + r.full_name.len()
                + r.short_name.len()
                + r.remote_name.as_ref().map_or(0, String::len)
                + r.tip_oid.len()
                + r.symref_target.as_ref().map_or(0, String::len)
                + r.author_name.len()
                + r.subject.len();
        }
        for t in &self.tags {
            bytes += std::mem::size_of::<TagSnapshot>()
                + t.full_name.len()
                + t.short_name.len()
                + t.object_id.len()
                + t.peeled_commit_id.as_ref().map_or(0, String::len)
                + t.subject.len();
        }
        for o in &self.other_refs {
            bytes += std::mem::size_of::<OtherRefSnapshot>()
                + o.full_name.len()
                + o.short_name.len()
                + o.object_id.len()
                + o.peeled_commit_id.as_ref().map_or(0, String::len);
        }
        for remote in &self.remotes {
            bytes += std::mem::size_of::<String>() + remote.len();
        }
        bytes += self.checkout_default_remote.as_ref().map_or(0, String::len);
        for (k, v) in &self.branch_remotes {
            bytes += k.len() + v.len() + 2 * std::mem::size_of::<String>();
        }
        if let Some(worktrees) = &self.worktrees {
            for w in worktrees {
                bytes += std::mem::size_of::<ParsedWorktree>()
                    + w.path.len()
                    + w.head.len()
                    + w.branch.as_ref().map_or(0, String::len);
            }
        }
        bytes
    }
}

// ---------------------------------------------------------------------------
// Bounded gix::ThreadSafeRepository handle pool
// ---------------------------------------------------------------------------

type ConfigStamp = Vec<(PathBuf, Option<FileIdentity>)>;

struct PooledRepo {
    repo: gix::ThreadSafeRepository,
    common_dir: PathBuf,
    config_stamp: ConfigStamp,
    last_used: Instant,
}

struct RepoHandlePool {
    max_entries: usize,
    entries: HashMap<PathBuf, PooledRepo>,
}

impl RepoHandlePool {
    fn new(max_entries: usize) -> Self {
        Self {
            max_entries,
            entries: HashMap::new(),
        }
    }

    fn get_or_open(&mut self, repo_path: &Path) -> Option<gix::Repository> {
        let key = normalize_pool_key(repo_path);
        let config_stamp = read_config_stamp(repo_path)?;
        let now = ref_cache::mono_now();

        if let Some(entry) = self.entries.get_mut(&key) {
            if entry.config_stamp == config_stamp {
                entry.last_used = now;
                return Some(entry.repo.to_thread_local());
            }
            self.entries.remove(&key);
        }

        let opened = gix::open(repo_path).ok()?;
        let common_dir = normalize_pool_key(opened.common_dir());
        let shared = opened.into_sync();
        let local = shared.to_thread_local();

        if self.entries.len() >= self.max_entries {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest_key);
            }
        }
        self.entries.insert(
            key,
            PooledRepo {
                repo: shared,
                common_dir,
                config_stamp,
                last_used: now,
            },
        );
        Some(local)
    }

    fn invalidate(&mut self, checkout: &Path, common_dir: Option<&Path>) {
        let checkout_norm = normalize_pool_key(checkout);
        let common_norm = common_dir.map(normalize_pool_key);
        self.entries.retain(|key, entry| {
            if key == checkout || key == &checkout_norm {
                return false;
            }
            if let Some(common) = common_dir {
                if entry.common_dir == common {
                    return false;
                }
            }
            if let Some(common_norm) = common_norm.as_ref() {
                if &entry.common_dir == common_norm {
                    return false;
                }
            }
            true
        });
    }

    fn clear(&mut self) -> usize {
        let evicted = self.entries.len();
        if evicted > 0 {
            self.entries.clear();
            self.entries.shrink_to_fit();
        }
        evicted
    }
}

fn handle_pool() -> &'static Mutex<RepoHandlePool> {
    static POOL: OnceLock<Mutex<RepoHandlePool>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(RepoHandlePool::new(MAX_POOLED_HANDLES)))
}

fn normalize_pool_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn read_config_stamp(repo: &Path) -> Option<ConfigStamp> {
    let (private, common) = crate::repository_trust::git_directories(repo).ok()?;
    let mut paths = Vec::with_capacity(10);
    paths.push(common.join("config"));
    paths.push(private.join("config.worktree"));
    paths.extend(ref_cache::user_config_paths());
    Some(
        paths
            .into_iter()
            .map(|p| {
                let id = FileIdentity::at(&p);
                (p, id)
            })
            .collect(),
    )
}

/// Returns true when the repository uses storage extensions or features that
/// `gix_snapshot` intentionally delegates to `git_cli` (reftable, replace refs).
fn is_unsupported_snapshot_repo(repo: &Path) -> bool {
    let Ok((_private, common)) = crate::repository_trust::git_directories(repo) else {
        return true;
    };
    if common.join("reftable").exists() {
        return true;
    }
    let replace_dir = common.join("refs").join("replace");
    std::fs::read_dir(&replace_dir).is_ok_and(|mut entries| entries.next().is_some())
}

fn has_legacy_remotes(common: &Path) -> bool {
    ["remotes", "branches"].iter().any(|dir| {
        std::fs::read_dir(common.join(dir)).is_ok_and(|mut entries| entries.next().is_some())
    })
}

/// Borrows a warm thread-local `gix::Repository` from the bounded pool after
/// enforcing repository trust and host-load admission.
///
/// Returns `Ok(None)` when the repository uses unsupported extensions
/// (reftables, replace refs) or cannot be opened by `gix`, signalling the
/// caller to fall back to `engine::git_cli`.
pub(crate) fn borrow_repo(repo: &Path) -> Result<Option<gix::Repository>, CommandError> {
    borrow_repo_inner(repo, "gix.handle", true)
}

/// Borrows a warm thread-local `gix::Repository` for [`crate::engine::gix_status`].
///
/// Enforces `require_git_safe` and `check_in_process_admission` on every borrow.
pub(crate) fn borrow_repo_for_status(repo: &Path) -> Result<Option<gix::Repository>, CommandError> {
    borrow_repo_inner(repo, "gix.status", false)
}

fn borrow_repo_inner(
    repo: &Path,
    admission_label: &str,
    reject_unsupported_refs: bool,
) -> Result<Option<gix::Repository>, CommandError> {
    crate::repository_trust::require_git_safe(repo)?;
    check_in_process_admission(admission_label)?;
    #[cfg(test)]
    if reject_unsupported_refs && process::forced_failure_active() {
        return Ok(None);
    }
    if reject_unsupported_refs && is_unsupported_snapshot_repo(repo) {
        return Ok(None);
    }
    let mut pool = handle_pool().lock().unwrap_or_else(PoisonError::into_inner);
    let Some(handle) = pool.get_or_open(repo) else {
        return Ok(None);
    };
    if reject_unsupported_refs && repo_uses_unsupported_features(&handle) {
        return Ok(None);
    }
    Ok(Some(handle))
}

fn repo_uses_unsupported_features(repo: &gix::Repository) -> bool {
    let config = repo.config_snapshot();
    if let Some(ref_storage) = config.string("extensions.refStorage") {
        if ref_storage.eq_ignore_ascii_case(b"reftable") {
            return true;
        }
    }
    if repo.common_dir().join("reftable").exists() {
        return true;
    }
    let replace_dir = repo.common_dir().join("refs").join("replace");
    std::fs::read_dir(&replace_dir).is_ok_and(|mut entries| entries.next().is_some())
}

// ---------------------------------------------------------------------------
// Bounded stamped RepoRefSnapshot cache
// ---------------------------------------------------------------------------

struct CachedSnapshot {
    stamp: Stamp,
    stored_at: Instant,
    common_dir: PathBuf,
    snapshot: Arc<RepoRefSnapshot>,
}

struct SnapshotCache {
    max_entries: usize,
    max_bytes: usize,
    max_single_bytes: usize,
    entries: HashMap<PathBuf, CachedSnapshot>,
}

impl SnapshotCache {
    fn new(max_entries: usize, max_bytes: usize, max_single_bytes: usize) -> Self {
        Self {
            max_entries,
            max_bytes,
            max_single_bytes,
            entries: HashMap::new(),
        }
    }

    fn get(&self, key: &Path, stamp: &Stamp) -> Option<Arc<RepoRefSnapshot>> {
        if !stamp.is_settled() {
            return None;
        }
        let entry = self.entries.get(key)?;
        let fresh = ref_cache::mono_now()
            .checked_duration_since(entry.stored_at)
            .is_some_and(|age| age < TTL);
        if fresh && &entry.stamp == stamp {
            Some(Arc::clone(&entry.snapshot))
        } else {
            None
        }
    }

    fn insert(
        &mut self,
        key: PathBuf,
        common_dir: PathBuf,
        stamp: Stamp,
        snapshot: Arc<RepoRefSnapshot>,
    ) {
        if !stamp.is_settled() || snapshot.approx_bytes > self.max_single_bytes {
            return;
        }
        self.entries.remove(&key);
        let needed = snapshot.approx_bytes;
        loop {
            let current_bytes: usize = self
                .entries
                .values()
                .map(|entry| entry.snapshot.approx_bytes)
                .sum();
            if self.entries.len() < self.max_entries && current_bytes + needed <= self.max_bytes {
                break;
            }
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.stored_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.entries.insert(
            key,
            CachedSnapshot {
                stamp,
                stored_at: ref_cache::mono_now(),
                common_dir,
                snapshot,
            },
        );
    }

    fn invalidate(&mut self, checkout: &Path, common_dir: Option<&Path>) {
        let checkout_norm = normalize_pool_key(checkout);
        let common_norm = common_dir.map(normalize_pool_key);
        self.entries.retain(|key, entry| {
            if key == checkout || key == &checkout_norm {
                return false;
            }
            if let Some(common) = common_dir {
                if entry.common_dir == common {
                    return false;
                }
            }
            if let Some(common_norm) = common_norm.as_ref() {
                if &entry.common_dir == common_norm {
                    return false;
                }
            }
            true
        });
    }

    fn clear(&mut self) -> usize {
        let evicted = self.entries.len();
        if evicted > 0 {
            self.entries.clear();
            self.entries.shrink_to_fit();
        }
        evicted
    }

    #[cfg(test)]
    fn total_bytes(&self) -> usize {
        self.entries
            .values()
            .map(|entry| entry.snapshot.approx_bytes)
            .sum()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

fn snapshot_cache() -> &'static Mutex<SnapshotCache> {
    static CACHE: OnceLock<Mutex<SnapshotCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(SnapshotCache::new(
            MAX_SNAPSHOT_ENTRIES,
            MAX_SNAPSHOT_BYTES,
            MAX_SINGLE_SNAPSHOT_BYTES,
        ))
    })
}

type BuildFlightKey = (PathBuf, u64, process::Admission);
type BuildFlights = crate::singleflight::SingleFlight<
    BuildFlightKey,
    Result<Option<Arc<RepoRefSnapshot>>, CommandError>,
>;

fn build_flights() -> &'static BuildFlights {
    static FLIGHTS: OnceLock<BuildFlights> = OnceLock::new();
    FLIGHTS.get_or_init(BuildFlights::default)
}

/// Immediately clears all cached snapshots and pooled handles for `checkout`
/// and any sibling worktree sharing `common_dir`. Called on repository trust
/// revocation.
pub(crate) fn invalidate_repo(checkout: &Path, common_dir: Option<&Path>) {
    snapshot_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .invalidate(checkout, common_dir);
    handle_pool()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .invalidate(checkout, common_dir);
}

/// Clears every cached snapshot and pooled handle across all repositories.
/// Called on trusted-folder revocation.
pub(crate) fn invalidate_all() {
    snapshot_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    handle_pool()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

/// Non-blocking idle trim: releases all cached snapshots and pooled handles,
/// returning the total number of evicted entries.
pub fn trim_idle() -> usize {
    let mut evicted = 0usize;
    if let Ok(mut cache) = snapshot_cache().try_lock() {
        evicted += cache.clear();
    }
    if let Ok(mut pool) = handle_pool().try_lock() {
        evicted += pool.clear();
    }
    evicted
}

// ---------------------------------------------------------------------------
// Snapshot lookup and construction
// ---------------------------------------------------------------------------

/// Returns a coherent [`RepoRefSnapshot`] for `repo`, reusing a cached entry
/// when the current ref-store [`Stamp`] matches and is settled within [`TTL`].
///
/// Enforces `repository_trust::require_git_safe` and
/// `engine::process::check_in_process_admission` on every call. Returns
/// `Ok(None)` when the repository uses unsupported features (reftables,
/// replace refs, unreadable refs, excessive ref count) so callers fall back
/// cleanly to `ref_cache` / `engine::git_cli`.
pub(crate) fn get_snapshot(repo: &Path) -> Result<Option<Arc<RepoRefSnapshot>>, CommandError> {
    get_snapshot_labeled(repo, "gix.snapshot")
}

/// Like [`get_snapshot`], but attributes host-load admission checks to
/// `admission_label` so deferral diagnostics keep the caller's operation name
/// (e.g. `"git worktree"`).
pub(crate) fn get_snapshot_labeled(
    repo: &Path,
    admission_label: &str,
) -> Result<Option<Arc<RepoRefSnapshot>>, CommandError> {
    crate::repository_trust::require_git_safe(repo)?;
    check_in_process_admission(admission_label)?;
    #[cfg(test)]
    if process::forced_failure_active() {
        return Ok(None);
    }

    if is_unsupported_snapshot_repo(repo) {
        return Ok(None);
    }

    let key = normalize_pool_key(repo);
    let stamp = ref_cache::stamp(repo, &[ALL_REFS]);

    if let Some(ref stamp) = stamp {
        let cache = snapshot_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(hit) = cache.get(&key, stamp) {
            return Ok(Some(hit));
        }
    }

    // Coalesce concurrent builds for the same stamp so multiple panels
    // refreshing together build the snapshot once (even inside RACY_WINDOW;
    // unsettled stamps are still never persisted to SnapshotCache).
    if let Some(fingerprint) = stamp.as_ref().map(Stamp::flight_fingerprint) {
        let flight_key = (key.clone(), fingerprint, process::current_admission());
        return build_flights().run(flight_key, || {
            build_and_store_snapshot(repo, &key, stamp, admission_label)
        });
    }

    build_and_store_snapshot(repo, &key, stamp, admission_label)
}

fn build_and_store_snapshot(
    repo_path: &Path,
    key: &Path,
    stamp: Option<Stamp>,
    admission_label: &str,
) -> Result<Option<Arc<RepoRefSnapshot>>, CommandError> {
    // Re-check cache in case a leader just populated it.
    if let Some(ref stamp) = stamp {
        let cache = snapshot_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(hit) = cache.get(key, stamp) {
            return Ok(Some(hit));
        }
    }

    let Some(repo) = borrow_repo_inner(repo_path, admission_label, true)? else {
        return Ok(None);
    };

    let common_dir = normalize_pool_key(repo.common_dir());
    let Some(snapshot) = build_snapshot_from_repo(&repo) else {
        return Ok(None);
    };
    #[cfg(test)]
    test_counters::record_snapshot_build(repo_path);
    let snapshot = Arc::new(snapshot);

    if let Some(stamp) = stamp {
        if stamp.is_settled() {
            snapshot_cache()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key.to_path_buf(), common_dir, stamp, Arc::clone(&snapshot));
        }
    }

    Ok(Some(snapshot))
}

fn build_snapshot_from_repo(repo: &gix::Repository) -> Option<RepoRefSnapshot> {
    let head = read_head_snapshot(repo)?;

    let config = repo.config_snapshot();
    let mut remotes: Vec<String> = repo
        .remote_names()
        .into_iter()
        .map(|name| name.to_str_lossy().into_owned())
        .collect();
    remotes.sort();
    remotes.dedup();

    let legacy_remotes = has_legacy_remotes(repo.common_dir());
    let checkout_default_remote = config
        .string("checkout.defaultRemote")
        .map(|v| v.to_str_lossy().into_owned());

    let mut branch_remotes: HashMap<String, String> = HashMap::new();
    if let Some(sections) = config.sections_by_name("branch") {
        for section in sections {
            let Some(branch_name) = section.header().subsection_name() else {
                continue;
            };
            let branch_str = branch_name.to_str_lossy().into_owned();
            if let Some(remote_val) = section.value("remote") {
                branch_remotes.insert(branch_str, remote_val.to_str_lossy().into_owned());
            }
        }
    }

    let refs = repo.references().ok()?;
    let all_iter = refs.all().ok()?;

    // First pass: collect raw refs so we can resolve upstream tracking targets
    // and remote HEADs coherently from the exact same ref enumeration.
    struct RawLocal {
        full_name: String,
        short_name: String,
        tip_oid: ObjectId,
        upstream_ref: Option<String>,
    }
    struct RawRemote {
        full_name: String,
        short_name: String,
        remote_name: Option<String>,
        tip_oid: Option<ObjectId>,
        is_remote_head: bool,
        symref_target: Option<String>,
    }
    struct RawTag {
        full_name: String,
        short_name: String,
        target_oid: ObjectId,
    }
    struct RawOther {
        full_name: String,
        short_name: String,
        target_oid: ObjectId,
    }

    let mut raw_locals: Vec<RawLocal> = Vec::new();
    let mut raw_remotes: Vec<RawRemote> = Vec::new();
    let mut raw_tags: Vec<RawTag> = Vec::new();
    let mut raw_others: Vec<RawOther> = Vec::new();
    let mut all_ref_tips: HashMap<String, String> = HashMap::new();
    let mut total_refs = 0usize;

    for reference_res in all_iter {
        total_refs += 1;
        if total_refs > MAX_SNAPSHOT_REFS {
            return None;
        }
        // Partial-failure semantics: an unreadable ref causes the whole
        // snapshot to fall back to `git_cli`, never silently dropped.
        let mut reference = reference_res.ok()?;
        let full_name = reference.name().as_bstr().to_str().ok()?.to_string();

        if let Some(short) = full_name.strip_prefix("refs/heads/") {
            let short_name = short.to_string();
            let upstream_ref = reference
                .remote_tracking_ref_name(gix::remote::Direction::Fetch)
                .transpose()
                .ok()
                .flatten()
                .and_then(|name| name.as_bstr().to_str().ok().map(str::to_string))
                .or_else(|| resolve_local_upstream_ref(&config, &short_name));
            let tip_oid = reference.peel_to_id().ok()?.detach();
            all_ref_tips.insert(full_name.clone(), tip_oid.to_string());
            raw_locals.push(RawLocal {
                full_name,
                short_name,
                tip_oid,
                upstream_ref,
            });
        } else if let Some(short) = full_name.strip_prefix("refs/remotes/") {
            let short_name = short.to_string();
            let symref_target = match reference.target() {
                gix::refs::TargetRef::Symbolic(target) => {
                    Some(target.as_bstr().to_str().ok()?.to_string())
                }
                gix::refs::TargetRef::Object(_) => None,
            };
            let remote_name = remotes::split_tracking_ref(&remotes, &short_name)
                .map(|(owner, _)| owner.to_string());
            let is_remote_head = remotes::split_tracking_ref(&remotes, &short_name)
                .is_some_and(|(_, branch)| branch == "HEAD");
            let tip_oid = reference.peel_to_id().ok().map(|id| id.detach());
            if let Some(oid) = tip_oid {
                all_ref_tips.insert(full_name.clone(), oid.to_string());
            }
            raw_remotes.push(RawRemote {
                full_name,
                short_name,
                remote_name,
                tip_oid,
                is_remote_head,
                symref_target,
            });
        } else if let Some(short) = full_name.strip_prefix("refs/tags/") {
            let short_name = short.to_string();
            let target_oid = match reference.target() {
                gix::refs::TargetRef::Object(id) => id.to_owned(),
                gix::refs::TargetRef::Symbolic(_) => reference.peel_to_id().ok()?.detach(),
            };
            raw_tags.push(RawTag {
                full_name,
                short_name,
                target_oid,
            });
        } else if let Some(short) = full_name.strip_prefix("refs/") {
            if short.is_empty() {
                continue;
            }
            let short_name = short.to_string();
            // Symbolic non-standard refs or broken refs: peel to object id.
            let Ok(target_oid) = reference.peel_to_id().map(|id| id.detach()) else {
                continue;
            };
            raw_others.push(RawOther {
                full_name,
                short_name,
                target_oid,
            });
        }
    }

    // Sort all collections lexicographically by full refname to match
    // `git for-each-ref`'s default refname order.
    raw_locals.sort_by(|a, b| a.full_name.cmp(&b.full_name));
    raw_remotes.sort_by(|a, b| a.full_name.cmp(&b.full_name));
    raw_tags.sort_by(|a, b| a.full_name.cmp(&b.full_name));
    raw_others.sort_by(|a, b| a.full_name.cmp(&b.full_name));

    let mut local_branches = Vec::with_capacity(raw_locals.len());
    for raw in raw_locals {
        let (committer_timestamp, author_name, subject) = read_commit_summary(repo, raw.tip_oid)?;
        let (upstream_short, upstream_tip_oid, upstream_is_gone) = match &raw.upstream_ref {
            Some(up_full) => {
                let short = shorten_upstream_ref(up_full);
                if let Some(tip) = all_ref_tips.get(up_full) {
                    (Some(short), Some(tip.clone()), false)
                } else {
                    (Some(short), None, true)
                }
            }
            None => (None, None, false),
        };
        local_branches.push(LocalBranchSnapshot {
            full_name: raw.full_name,
            short_name: raw.short_name,
            tip_oid: raw.tip_oid.to_string(),
            upstream_ref: raw.upstream_ref,
            upstream_short,
            upstream_tip_oid,
            upstream_is_gone,
            committer_timestamp,
            author_name,
            subject,
        });
    }

    let mut remote_branches = Vec::with_capacity(raw_remotes.len());
    for raw in raw_remotes {
        let (tip_oid, committer_timestamp, author_name, subject) = match raw.tip_oid {
            Some(oid) => {
                let (ts, author, subj) = read_commit_summary(repo, oid)?;
                (oid.to_string(), ts, author, subj)
            }
            // Dangling symbolic remote HEAD (e.g. origin/HEAD pointing to a deleted branch)
            None if raw.is_remote_head => (String::new(), 0, String::new(), String::new()),
            None => return None,
        };
        remote_branches.push(RemoteBranchSnapshot {
            full_name: raw.full_name,
            short_name: raw.short_name,
            remote_name: raw.remote_name,
            tip_oid,
            is_remote_head: raw.is_remote_head,
            symref_target: raw.symref_target,
            committer_timestamp,
            author_name,
            subject,
        });
    }

    let mut tags = Vec::with_capacity(raw_tags.len());
    for raw in raw_tags {
        let (peeled_commit_id, creatordate, subject) =
            read_tag_or_ref_metadata(repo, raw.target_oid)?;
        tags.push(TagSnapshot {
            full_name: raw.full_name,
            short_name: raw.short_name,
            object_id: raw.target_oid.to_string(),
            peeled_commit_id,
            creatordate,
            subject,
        });
    }

    let mut other_refs = Vec::with_capacity(raw_others.len());
    for raw in raw_others {
        let (peeled_commit_id, creatordate, _subject) =
            read_tag_or_ref_metadata(repo, raw.target_oid)?;
        other_refs.push(OtherRefSnapshot {
            full_name: raw.full_name,
            short_name: raw.short_name,
            object_id: raw.target_oid.to_string(),
            peeled_commit_id,
            creatordate,
        });
    }

    let worktrees = read_worktrees_from_repo(repo);

    let mut snapshot = RepoRefSnapshot {
        head,
        local_branches,
        remote_branches,
        tags,
        other_refs,
        remotes,
        has_legacy_remotes: legacy_remotes,
        checkout_default_remote,
        branch_remotes,
        worktrees,
        approx_bytes: 0,
    };
    snapshot.approx_bytes = snapshot.estimate_bytes();
    Some(snapshot)
}

fn read_head_snapshot(repo: &gix::Repository) -> Option<HeadSnapshot> {
    let head = repo.head().ok()?.detach_repo();
    match head {
        gix::HeadOwned::Symbolic(reference) => {
            let target = reference.name.as_bstr().to_str().ok()?.to_string();
            let commit_id = match reference.target {
                gix::refs::Target::Object(id) => Some(id.to_string()),
                gix::refs::Target::Symbolic(_) => {
                    repo.head_id().ok().map(|id| id.detach().to_string())
                }
            };
            if let Some(name) = target.strip_prefix("refs/heads/") {
                Some(HeadSnapshot::SymbolicBranch {
                    name: name.to_string(),
                    commit_id,
                })
            } else {
                Some(HeadSnapshot::SymbolicOther { target, commit_id })
            }
        }
        gix::HeadOwned::Unborn(full_name) => {
            let target = full_name.as_bstr().to_str().ok()?.to_string();
            if let Some(name) = target.strip_prefix("refs/heads/") {
                Some(HeadSnapshot::SymbolicBranch {
                    name: name.to_string(),
                    commit_id: None,
                })
            } else {
                Some(HeadSnapshot::SymbolicOther {
                    target,
                    commit_id: None,
                })
            }
        }
        gix::HeadOwned::Detached { target, .. } => Some(HeadSnapshot::Detached {
            commit_id: target.to_string(),
        }),
    }
}

fn resolve_local_upstream_ref(config: &gix::config::Snapshot<'_>, branch: &str) -> Option<String> {
    let remote = config.string_by("branch", Some(branch.into()), "remote")?;
    if remote.as_bstr() != "." {
        return None;
    }
    let merge = config.string_by("branch", Some(branch.into()), "merge")?;
    let merge_str = merge.to_str().ok()?;
    if merge_str.starts_with("refs/") {
        Some(merge_str.to_string())
    } else {
        Some(format!("refs/heads/{merge_str}"))
    }
}

fn shorten_upstream_ref(full_ref: &str) -> String {
    if let Some(rest) = full_ref.strip_prefix("refs/remotes/") {
        rest.to_string()
    } else if let Some(rest) = full_ref.strip_prefix("refs/heads/") {
        rest.to_string()
    } else {
        full_ref.to_string()
    }
}

fn read_commit_summary(repo: &gix::Repository, oid: ObjectId) -> Option<(i64, String, String)> {
    let object = repo.find_object(oid).ok()?;
    let commit = object.peel_to_commit().ok()?;
    let decoded = commit.decode().ok()?;
    let committer_ts = decoded.committer().ok()?.seconds();
    let author = decoded.author().ok()?.name.to_str_lossy().into_owned();
    let subject = first_line_subject(decoded.message.to_str_lossy().as_ref());
    Some((committer_ts, author, subject))
}

fn read_tag_or_ref_metadata(
    repo: &gix::Repository,
    oid: ObjectId,
) -> Option<(Option<String>, i64, String)> {
    let object = repo.find_object(oid).ok()?;
    match object.kind {
        Kind::Tag => {
            let tag = object.into_tag();
            let decoded = tag.decode().ok()?;
            let tagger_ts = decoded
                .tagger()
                .ok()
                .flatten()
                .map(|sig| sig.seconds())
                .unwrap_or(0);
            let subject = first_line_subject(decoded.message.to_str_lossy().as_ref());
            let peeled = repo
                .find_object(oid)
                .ok()
                .and_then(|obj| obj.peel_to_kind(Kind::Commit).ok())
                .map(|c| c.id.to_string());
            // When an annotated tag has no tagger date, Git falls back to 0.
            Some((peeled, tagger_ts, subject))
        }
        Kind::Commit => {
            let commit = object.into_commit();
            let decoded = commit.decode().ok()?;
            let committer_ts = decoded.committer().ok()?.seconds();
            let subject = first_line_subject(decoded.message.to_str_lossy().as_ref());
            Some((Some(oid.to_string()), committer_ts, subject))
        }
        Kind::Tree | Kind::Blob => Some((None, 0, String::new())),
    }
}

fn first_line_subject(message: &str) -> String {
    let trimmed = message.trim_start_matches(['\n', '\r']);
    let first_para = trimmed.split("\n\n").next().unwrap_or(trimmed);
    first_para
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn read_worktrees_from_repo(repo: &gix::Repository) -> Option<Vec<ParsedWorktree>> {
    let mut out = Vec::new();
    let main = repo.main_repo().ok()?;
    out.push(parsed_worktree_for_main(&main)?);

    let proxies = repo.worktrees().ok()?;
    for proxy in proxies {
        let is_locked = proxy.is_locked();
        let is_prunable = proxy.is_prunable();
        let base = proxy.base().ok()?;
        let path = canonical_worktree_path(&base)?;
        let wt_repo = proxy.into_repo_with_possibly_inaccessible_worktree().ok()?;
        let (head, branch, is_detached) = worktree_head_fields(&wt_repo)?;
        out.push(ParsedWorktree {
            path,
            head,
            branch,
            is_bare: false,
            is_detached,
            is_locked,
            is_prunable,
        });
    }
    Some(out)
}

fn parsed_worktree_for_main(main: &gix::Repository) -> Option<ParsedWorktree> {
    if main.is_bare() {
        let path = canonical_worktree_path(main.git_dir())?;
        return Some(ParsedWorktree {
            path,
            head: String::new(),
            branch: None,
            is_bare: true,
            is_detached: false,
            is_locked: false,
            is_prunable: false,
        });
    }
    let workdir = main.workdir()?;
    let path = canonical_worktree_path(workdir)?;
    let (head, branch, is_detached) = worktree_head_fields(main)?;
    Some(ParsedWorktree {
        path,
        head,
        branch,
        is_bare: false,
        is_detached,
        is_locked: false,
        is_prunable: false,
    })
}

fn worktree_head_fields(repo: &gix::Repository) -> Option<(String, Option<String>, bool)> {
    let head = repo.head().ok()?.detach_repo();
    let null_oid = ObjectId::null(repo.object_hash()).to_string();
    match head {
        gix::HeadOwned::Symbolic(reference) => {
            let target = reference.name.as_bstr().to_str().ok()?;
            let branch = target
                .strip_prefix("refs/heads/")
                .unwrap_or(target)
                .to_string();
            let oid = match reference.target {
                gix::refs::Target::Object(id) => id.to_string(),
                gix::refs::Target::Symbolic(_) => repo
                    .head_id()
                    .ok()
                    .map(|id| id.detach().to_string())
                    .unwrap_or(null_oid),
            };
            Some((oid, Some(branch), false))
        }
        gix::HeadOwned::Unborn(full_name) => {
            let target = full_name.as_bstr().to_str().ok()?;
            let branch = target
                .strip_prefix("refs/heads/")
                .unwrap_or(target)
                .to_string();
            Some((null_oid, Some(branch), false))
        }
        gix::HeadOwned::Detached { target, .. } => Some((target.to_string(), None, true)),
    }
}

fn canonical_worktree_path(path: &Path) -> Option<String> {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = resolved.to_str()?;
    Some(text.to_string())
}

// ---------------------------------------------------------------------------
// Fresh symbolic-ref lookup (for uncached / destructive callers)
// ---------------------------------------------------------------------------

/// Reads a single symbolic ref's immediate target fresh from disk via a pooled
/// `gix` handle (bypassing the snapshot cache).
///
/// Returns:
/// - `Ok(Some(Some(target)))` when `refname` is a symbolic ref.
/// - `Ok(Some(None))` when `refname` is a direct (non-symbolic) ref or absent
///   (matching `git symbolic-ref --quiet <refname>` exit 1).
/// - `Ok(None)` when the repository is unsupported or the ref could not be
///   classified cleanly, signalling the caller to fall back to `git symbolic-ref`.
pub(crate) fn read_symbolic_ref_fresh(
    repo: &Path,
    refname: &str,
) -> Result<Option<Option<String>>, CommandError> {
    let Some(handle) = borrow_repo(repo)? else {
        return Ok(None);
    };
    let result = match handle.try_find_reference(refname) {
        Ok(Some(reference)) => match reference.target() {
            gix::refs::TargetRef::Symbolic(target) => {
                let Some(text) = target.as_bstr().to_str().ok() else {
                    return Ok(None);
                };
                Ok(Some(Some(text.to_string())))
            }
            gix::refs::TargetRef::Object(_) => Ok(Some(None)),
        },
        Ok(None) => Ok(Some(None)),
        Err(_) => Ok(None),
    };
    result
}

// ---------------------------------------------------------------------------
// In-process ODB blob read (Requirement 6)
// ---------------------------------------------------------------------------

/// Reads a blob by hex `oid` directly from the `gix` ODB while enforcing
/// `max_bytes` before decompressing/reading the full payload.
///
/// Returns `Ok(OdbBlobOutcome::Fallback)` when the object is missing (including
/// partial-clone promisor objects) or when the repository is unsupported so the
/// caller falls back to `git cat-file`.
pub(crate) fn read_sized_blob(
    repo: &Path,
    oid_hex: &str,
    max_bytes: u64,
) -> Result<OdbBlobOutcome, CommandError> {
    let Some(handle) = borrow_repo(repo)? else {
        return Ok(OdbBlobOutcome::Fallback);
    };
    let Ok(oid) = ObjectId::from_hex(oid_hex.as_bytes()) else {
        return Ok(OdbBlobOutcome::Fallback);
    };
    let Ok(header) = handle.find_header(oid) else {
        // Missing or promisor-backed object: let `git cat-file` fetch or report.
        return Ok(OdbBlobOutcome::Fallback);
    };
    if header.kind() != Kind::Blob {
        return Ok(OdbBlobOutcome::Fallback);
    }
    let size = header.size();
    if size > max_bytes {
        return Err(format!(
            "file exceeds the {} MB working-tree size limit",
            max_bytes / (1024 * 1024)
        )
        .into());
    }
    let Ok(blob) = handle.find_blob(oid) else {
        return Ok(OdbBlobOutcome::Fallback);
    };
    if blob.data.len() as u64 != size {
        return Err("Git object size did not match object database header".into());
    }
    Ok(OdbBlobOutcome::Bytes(blob.data.clone()))
}

// ---------------------------------------------------------------------------
// In-process ahead/behind commit-graph evaluator (Requirement 7)
// ---------------------------------------------------------------------------

/// Evaluates `(ahead, behind)` of `tip_hex` relative to `base_hex` in-process
/// using `gix` commit-graph / ODB traversal.
///
/// Returns `Ok(None)` when the repository is shallow, has replace refs, has no
/// commit-graph while `options.require_commit_graph` is true, is missing a
/// commit object, or exceeds the traversal budget — signalling the caller to
/// fall back to `git`.
pub(crate) fn ahead_behind_pair(
    repo: &Path,
    base_hex: &str,
    tip_hex: &str,
    options: AheadBehindOptions,
) -> Result<Option<(usize, usize)>, CommandError> {
    crate::repository_trust::require_git_safe(repo)?;
    check_in_process_admission("gix.ahead_behind")?;
    #[cfg(test)]
    if process::forced_failure_active() {
        return Ok(None);
    }
    if base_hex == tip_hex {
        return Ok(Some((0, 0)));
    }
    let Some(handle) = borrow_repo(repo)? else {
        return Ok(None);
    };
    let Ok(base_oid) = ObjectId::from_hex(base_hex.as_bytes()) else {
        return Ok(None);
    };
    let Ok(tip_oid) = ObjectId::from_hex(tip_hex.as_bytes()) else {
        return Ok(None);
    };
    if handle.is_shallow().unwrap_or(true) {
        return Ok(None);
    }
    let cg = handle.commit_graph_if_enabled().ok().flatten();
    if options.require_commit_graph && cg.is_none() {
        return Ok(None);
    }
    let budget = options.max_visits.unwrap_or(if cg.is_some() {
        COMMIT_GRAPH_VISIT_BUDGET
    } else {
        ODB_VISIT_BUDGET
    });
    Ok(compute_ahead_behind_with_graph(
        &handle,
        cg.as_ref(),
        base_oid,
        tip_oid,
        budget,
    ))
}

/// Evaluates `(ahead, behind)` for a batch of `tip_oids` against one
/// `base_hex`, sharing one pooled `gix::Repository`, one commit-graph handle,
/// and deduplicating identical tip OIDs.
///
/// Returns `Ok(None)` if the repository cannot be evaluated in-process (shallow,
/// unsupported, missing commit-graph when required, or any tip exceeded the
/// traversal budget).
pub(crate) fn ahead_behind_batch(
    repo: &Path,
    base_hex: &str,
    tip_hexes: &[&str],
    options: AheadBehindOptions,
) -> Result<Option<AheadBehindMap>, CommandError> {
    crate::repository_trust::require_git_safe(repo)?;
    check_in_process_admission("gix.ahead_behind")?;
    #[cfg(test)]
    if process::forced_failure_active() {
        return Ok(None);
    }
    if tip_hexes.is_empty() {
        return Ok(Some(HashMap::new()));
    }
    let Some(handle) = borrow_repo(repo)? else {
        return Ok(None);
    };
    let Ok(base_oid) = ObjectId::from_hex(base_hex.as_bytes()) else {
        return Ok(None);
    };
    if handle.is_shallow().unwrap_or(true) {
        return Ok(None);
    }
    let cg = handle.commit_graph_if_enabled().ok().flatten();
    if options.require_commit_graph && cg.is_none() {
        return Ok(None);
    }
    let budget = options.max_visits.unwrap_or(if cg.is_some() {
        COMMIT_GRAPH_VISIT_BUDGET
    } else {
        ODB_VISIT_BUDGET
    });

    let mut out = HashMap::with_capacity(tip_hexes.len());
    let mut seen = HashSet::with_capacity(tip_hexes.len());
    for &tip_hex in tip_hexes {
        if !seen.insert(tip_hex) {
            continue;
        }
        if tip_hex == base_hex {
            out.insert(tip_hex.to_string(), (0, 0));
            continue;
        }
        let Ok(tip_oid) = ObjectId::from_hex(tip_hex.as_bytes()) else {
            return Ok(None);
        };
        let Some(counts) =
            compute_ahead_behind_with_graph(&handle, cg.as_ref(), base_oid, tip_oid, budget)
        else {
            return Ok(None);
        };
        out.insert(tip_hex.to_string(), counts);
    }
    Ok(Some(out))
}

/// Two-color timestamp-ordered paint-down-to-common traversal matching
/// `git rev-list --left-right --count <base>...<tip>` (returns `(ahead, behind)`
/// where `ahead = tip-only`, `behind = base-only`).
fn compute_ahead_behind_with_graph(
    repo: &gix::Repository,
    cg: Option<&gix::commitgraph::Graph>,
    base_oid: ObjectId,
    tip_oid: ObjectId,
    visit_budget: usize,
) -> Option<(usize, usize)> {
    if base_oid == tip_oid {
        return Some((0, 0));
    }

    const BASE: u8 = 1;
    const TIP: u8 = 2;
    const COMMON: u8 = BASE | TIP;

    #[derive(Clone, Copy, Eq, PartialEq)]
    struct QueueItem {
        timestamp: i64,
        oid: ObjectId,
    }

    impl Ord for QueueItem {
        fn cmp(&self, other: &Self) -> Ordering {
            self.timestamp
                .cmp(&other.timestamp)
                .then_with(|| self.oid.cmp(&other.oid))
        }
    }

    impl PartialOrd for QueueItem {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    const COMMON_SLOP_SECS: i64 = 86_400;

    let mut graph = repo.revision_graph::<()>(cg);
    let mut flags: HashMap<ObjectId, u8> = HashMap::new();
    let mut timestamps: HashMap<ObjectId, i64> = HashMap::new();
    let mut in_queue: HashSet<ObjectId> = HashSet::new();
    let mut heap: BinaryHeap<QueueItem> = BinaryHeap::new();
    let mut non_common_in_queue: usize = 0;
    let mut saw_clock_skew = false;

    let base_ts = graph
        .try_lookup(&base_oid)
        .ok()??
        .committer_timestamp()
        .ok()?;
    let tip_ts = graph
        .try_lookup(&tip_oid)
        .ok()??
        .committer_timestamp()
        .ok()?;

    flags.insert(base_oid, BASE);
    timestamps.insert(base_oid, base_ts);
    in_queue.insert(base_oid);
    heap.push(QueueItem {
        timestamp: base_ts,
        oid: base_oid,
    });
    non_common_in_queue += 1;

    flags.insert(tip_oid, TIP);
    timestamps.insert(tip_oid, tip_ts);
    in_queue.insert(tip_oid);
    heap.push(QueueItem {
        timestamp: tip_ts,
        oid: tip_oid,
    });
    non_common_in_queue += 1;

    let mut visited: usize = 0;
    let mut parents_buf: Vec<ObjectId> = Vec::with_capacity(4);

    while let Some(item) = heap.pop() {
        in_queue.remove(&item.oid);
        let cur_flags = *flags.get(&item.oid).unwrap_or(&0);
        if cur_flags != COMMON {
            non_common_in_queue = non_common_in_queue.saturating_sub(1);
        }

        // Once no BASE-only or TIP-only commits remain in the heap, COMMON only
        // needs to keep walking through parents whose timestamps are still
        // recent enough to reach an already-popped non-COMMON commit (which
        // happens whenever commits share a second or have minor clock skew).
        let drain_common_cutoff = if non_common_in_queue == 0 && cur_flags == COMMON {
            let min_interesting_ts = flags
                .iter()
                .filter(|&(_, &f)| f != COMMON)
                .filter_map(|(oid, _)| timestamps.get(oid).copied())
                .min();
            match min_interesting_ts {
                None => break,
                Some(ts) => Some(ts.saturating_sub(COMMON_SLOP_SECS)),
            }
        } else {
            None
        };

        visited += 1;
        if visited > visit_budget {
            return None;
        }

        parents_buf.clear();
        {
            let commit = graph.try_lookup(&item.oid).ok()??;
            for parent_res in commit.iter_parents() {
                parents_buf.push(parent_res.ok()?);
            }
        }

        for &parent in &parents_buf {
            let prev = flags.get(&parent).copied().unwrap_or(0);
            let parent_ts = if let Some(&ts) = timestamps.get(&parent) {
                ts
            } else {
                let ts = graph
                    .try_lookup(&parent)
                    .ok()??
                    .committer_timestamp()
                    .ok()?;
                timestamps.insert(parent, ts);
                ts
            };
            if parent_ts > item.timestamp {
                saw_clock_skew = true;
            }
            if let Some(cutoff) = drain_common_cutoff {
                if prev == 0 && !saw_clock_skew && parent_ts < cutoff {
                    // Unvisited parent strictly older than every remaining
                    // non-common commit (plus skew slop) cannot reach them.
                    continue;
                }
            }
            let next = prev | cur_flags;
            if next == prev {
                continue;
            }
            flags.insert(parent, next);

            let was_in_queue = in_queue.contains(&parent);
            if was_in_queue {
                if prev != COMMON && next == COMMON {
                    non_common_in_queue = non_common_in_queue.saturating_sub(1);
                }
            } else {
                in_queue.insert(parent);
                heap.push(QueueItem {
                    timestamp: parent_ts,
                    oid: parent,
                });
                if next != COMMON {
                    non_common_in_queue += 1;
                }
            }
        }

        if non_common_in_queue == 0 && heap.is_empty() {
            break;
        }
    }

    let mut ahead = 0usize;
    let mut behind = 0usize;
    for &f in flags.values() {
        if f == TIP {
            ahead += 1;
        } else if f == BASE {
            behind += 1;
        }
    }
    Some((ahead, behind))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_reader::{self, GitReader};
    use crate::engine::ref_cache::ManualClock;
    use crate::engine::worktree;
    use crate::graph::{list_ref_decorations, RefKind, RefScope};
    use crate::procguard::LockedSpawn;
    use std::process::Command;
    use std::time::Duration;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output_locked()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} failed in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().expect("tempdir");
        git(dir.path(), &["init", "-q", "-b", "main"]);
        git(dir.path(), &["config", "user.name", "Test"]);
        git(dir.path(), &["config", "user.email", "test@example.com"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join("README.md"), "hello\n").unwrap();
        git(dir.path(), &["add", "README.md"]);
        git(dir.path(), &["commit", "-q", "-m", "initial commit"]);
        crate::test_support::trust_repo(dir.path());
        dir
    }

    #[test]
    fn parity_head_branches_tags_decorations_and_worktrees() {
        let dir = init_repo();
        let root = dir.path();
        let root_str = root.to_str().unwrap();

        // Create diverged feature branch + annotated & lightweight tags + custom ref + linked worktree
        git(root, &["checkout", "-q", "-b", "feature/alpha"]);
        std::fs::write(root.join("alpha.txt"), "alpha\n").unwrap();
        git(root, &["add", "alpha.txt"]);
        git(root, &["commit", "-q", "-m", "feat: alpha"]);
        git(root, &["tag", "-a", "v1.0.0", "-m", "Release 1.0"]);
        git(root, &["tag", "light-v1"]);
        git(root, &["checkout", "-q", "main"]);
        std::fs::write(root.join("main2.txt"), "main2\n").unwrap();
        git(root, &["add", "main2.txt"]);
        git(root, &["commit", "-q", "-m", "chore: main 2"]);

        let head_oid = git(root, &["rev-parse", "HEAD"]).trim().to_string();
        git(root, &["update-ref", "refs/custom/checkpoint-1", &head_oid]);

        let wt_parent = tempfile::TempDir::new().unwrap();
        let wt_dir = wt_parent.path().join("linked-wt");
        git(
            root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "wt/linked",
                wt_dir.to_str().unwrap(),
            ],
        );
        git(root, &["worktree", "lock", wt_dir.to_str().unwrap()]);

        // Verify snapshot is built in-process
        let snap = get_snapshot(root)
            .expect("get_snapshot ok")
            .expect("supported repo yields snapshot");
        assert_eq!(snap.head.commit_id(), Some(head_oid.as_str()));
        assert_eq!(
            snap.head.local_branch_name().unwrap().as_deref(),
            Some("main")
        );

        // head_id and current_branch parity
        assert_eq!(GitReader::head_id(root_str).unwrap(), head_oid);
        assert_eq!(
            GitReader::current_branch(root_str).unwrap().as_deref(),
            Some("main")
        );
        assert_eq!(
            git_reader::head_branch_cached(root).unwrap().as_deref(),
            Some("main")
        );

        // list_branches parity: main (default, current, 0/0), feature/alpha (1 ahead, 1 behind)
        let branches = GitReader::list_branches(root_str).unwrap();
        let main_b = branches.iter().find(|b| b.name == "main").expect("main");
        assert!(main_b.is_current && main_b.is_default);
        assert_eq!(
            (main_b.commits_ahead_of_base, main_b.commits_behind_base),
            (0, 0)
        );

        let alpha_b = branches
            .iter()
            .find(|b| b.name == "feature/alpha")
            .expect("feature/alpha");
        assert!(!alpha_b.is_current && !alpha_b.is_default);
        assert_eq!(
            (alpha_b.commits_ahead_of_base, alpha_b.commits_behind_base),
            (1, 1)
        );
        assert_eq!(alpha_b.compared_to.as_deref(), Some("main"));

        // list_tags parity
        let tag_list = GitReader::list_tags(root_str).unwrap();
        assert_eq!(tag_list.tags.len(), 2);
        let ann = tag_list.tags.iter().find(|t| t.name == "v1.0.0").unwrap();
        assert_eq!(ann.message.as_deref(), Some("Release 1.0"));
        assert_eq!((ann.commits_ahead_of_base, ann.commits_behind_base), (1, 1));

        // graph::refs decorations parity (Named vs All)
        let named = list_ref_decorations(root_str, RefScope::Named).unwrap();
        assert!(!named.decorations.iter().any(|d| d.kind == RefKind::Other));
        let all = list_ref_decorations(root_str, RefScope::All).unwrap();
        assert!(all
            .decorations
            .iter()
            .any(|d| d.kind == RefKind::Other && d.name == "custom/checkpoint-1"));

        // worktree entries parity (main + locked linked worktree)
        let entries = worktree::read_worktree_entries(root).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].branch.as_deref(), Some("main"));
        assert!(!entries[0].is_locked);
        assert_eq!(entries[1].branch.as_deref(), Some("wt/linked"));
        assert!(entries[1].is_locked);
        assert!(!entries[1].is_prunable);

        // Detached HEAD parity
        git(root, &["checkout", "-q", "--detach", "HEAD"]);
        assert_eq!(GitReader::current_branch(root_str).unwrap(), None);
        assert_eq!(git_reader::head_branch_cached(root).unwrap(), None);
        let detached_decor = list_ref_decorations(root_str, RefScope::Named).unwrap();
        assert!(detached_decor
            .decorations
            .iter()
            .any(|d| d.kind == RefKind::Head && d.is_head && d.commit_id == head_oid));
    }

    #[test]
    fn parity_odb_blob_read_and_size_guard() {
        let dir = init_repo();
        let root = dir.path();
        let blob_oid = git(root, &["rev-parse", "HEAD:README.md"])
            .trim()
            .to_string();

        // Normal in-process read matches git cat-file blob
        match read_sized_blob(root, &blob_oid, 1024).unwrap() {
            OdbBlobOutcome::Bytes(bytes) => assert_eq!(bytes, b"hello\n"),
            OdbBlobOutcome::Fallback => panic!("expected in-process blob bytes"),
        }

        // Size limit enforced before reading blob payload
        let err = read_sized_blob(root, &blob_oid, 2).expect_err("must reject oversized blob");
        assert!(err.message().contains("size limit"), "{err:?}");

        // Missing object falls back cleanly
        let missing = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
        assert!(matches!(
            read_sized_blob(root, missing, 1024).unwrap(),
            OdbBlobOutcome::Fallback
        ));
    }

    #[test]
    fn parity_ahead_behind_with_commit_graph_and_budget_fallback() {
        let dir = init_repo();
        let root = dir.path();
        let base_oid = git(root, &["rev-parse", "HEAD"]).trim().to_string();

        git(root, &["checkout", "-q", "-b", "topic"]);
        for i in 1..=3 {
            std::fs::write(root.join(format!("t{i}.txt")), format!("{i}\n")).unwrap();
            git(root, &["add", "."]);
            git(root, &["commit", "-q", "-m", &format!("topic {i}")]);
        }
        let topic_oid = git(root, &["rev-parse", "HEAD"]).trim().to_string();

        git(root, &["checkout", "-q", "main"]);
        for i in 1..=2 {
            std::fs::write(root.join(format!("m{i}.txt")), format!("{i}\n")).unwrap();
            git(root, &["add", "."]);
            git(root, &["commit", "-q", "-m", &format!("main {i}")]);
        }
        let main_oid = git(root, &["rev-parse", "HEAD"]).trim().to_string();

        // Without commit-graph: require_commit_graph=true falls back (Ok(None))
        assert_eq!(
            ahead_behind_pair(
                root,
                &main_oid,
                &topic_oid,
                AheadBehindOptions {
                    require_commit_graph: true,
                    max_visits: None,
                },
            )
            .unwrap(),
            None
        );

        // Without commit-graph: default options evaluate in-process accurately
        assert_eq!(
            ahead_behind_pair(root, &main_oid, &topic_oid, AheadBehindOptions::default()).unwrap(),
            Some((3, 2))
        );
        assert_eq!(
            ahead_behind_pair(root, &base_oid, &topic_oid, AheadBehindOptions::default()).unwrap(),
            Some((3, 0))
        );

        // Exceeded traversal budget falls back cleanly
        assert_eq!(
            ahead_behind_pair(
                root,
                &main_oid,
                &topic_oid,
                AheadBehindOptions {
                    require_commit_graph: false,
                    max_visits: Some(1),
                },
            )
            .unwrap(),
            None
        );

        // With commit-graph written: require_commit_graph=true succeeds and matches git
        git(root, &["commit-graph", "write", "--reachable"]);
        assert_eq!(
            ahead_behind_pair(
                root,
                &main_oid,
                &topic_oid,
                AheadBehindOptions {
                    require_commit_graph: true,
                    max_visits: None,
                },
            )
            .unwrap(),
            Some((3, 2))
        );
    }

    #[test]
    fn invalidation_on_ref_move_head_switch_config_edit_ttl_and_trust_revoke() {
        let _held = ref_cache::retention();
        let dir = init_repo();
        let root = dir.path();
        let clock = ManualClock::install();
        // Move clock past RACY_WINDOW so the snapshot is eligible for caching.
        clock.advance(Duration::from_secs(10));

        let snap1 = get_snapshot(root).unwrap().expect("snapshot 1");
        let snap2 = get_snapshot(root).unwrap().expect("snapshot 2");
        assert!(
            Arc::ptr_eq(&snap1, &snap2),
            "same settled stamp must return the cached Arc<RepoRefSnapshot>"
        );

        // 1. Moving a ref invalidates immediately
        git(root, &["branch", "moved-branch"]);
        clock.advance(Duration::from_secs(10));
        let snap3 = get_snapshot(root).unwrap().expect("snapshot 3");
        assert!(!Arc::ptr_eq(&snap2, &snap3));
        assert!(snap3
            .local_branches
            .iter()
            .any(|b| b.short_name == "moved-branch"));

        // 2. Switching HEAD invalidates immediately
        git(root, &["checkout", "-q", "moved-branch"]);
        clock.advance(Duration::from_secs(10));
        let snap4 = get_snapshot(root).unwrap().expect("snapshot 4");
        assert_eq!(
            snap4.head.local_branch_name().unwrap().as_deref(),
            Some("moved-branch")
        );

        // 3. Editing config invalidates both pooled handle and snapshot
        git(
            root,
            &["remote", "add", "upstream", "https://example.com/repo.git"],
        );
        clock.advance(Duration::from_secs(10));
        let snap5 = get_snapshot(root).unwrap().expect("snapshot 5");
        assert!(snap5.remotes.iter().any(|r| r == "upstream"));

        // 4. Advancing clock past TTL expires cached snapshot
        clock.advance(TTL + Duration::from_secs(1));
        let snap6 = get_snapshot(root).unwrap().expect("snapshot 6");
        assert!(
            !Arc::ptr_eq(&snap5, &snap6),
            "snapshot must not be served past TTL"
        );

        // 5. Revoking repository trust clears caches and refuses subsequent reads
        crate::repository_trust::revoke(root.to_str().unwrap()).expect("revoke trust");
        let err = get_snapshot(root).expect_err("revoked repo must be refused");
        assert!(
            err.message().contains(crate::repository_trust::REQUIRED),
            "expected trust refusal, got: {err:?}"
        );
        let handle_err = borrow_repo(root).expect_err("revoked repo must refuse handle borrow");
        assert!(
            handle_err
                .message()
                .contains(crate::repository_trust::REQUIRED),
            "expected trust refusal on borrow, got: {handle_err:?}"
        );
    }

    #[test]
    fn memory_bounds_evict_oldest_and_trim_idle_clears_all() {
        let _held = ref_cache::retention();
        let dir = init_repo();
        let root = dir.path();
        let clock = ManualClock::install();
        clock.advance(Duration::from_secs(10));
        let stamp = ref_cache::stamp(root, &[ALL_REFS]).expect("settled stamp");
        assert!(stamp.is_settled());

        // Unit-test SnapshotCache byte and entry eviction deterministically
        let mut cache = SnapshotCache::new(2, 500, 300);
        let make_snap = |bytes: usize| {
            Arc::new(RepoRefSnapshot {
                head: HeadSnapshot::Detached {
                    commit_id: "a".repeat(40),
                },
                local_branches: Vec::new(),
                remote_branches: Vec::new(),
                tags: Vec::new(),
                other_refs: Vec::new(),
                remotes: Vec::new(),
                has_legacy_remotes: false,
                checkout_default_remote: None,
                branch_remotes: HashMap::new(),
                worktrees: None,
                approx_bytes: bytes,
            })
        };

        // Oversized single entry is never stored
        cache.insert(
            PathBuf::from("/oversized"),
            PathBuf::from("/oversized/.git"),
            stamp.clone(),
            make_snap(350),
        );
        assert_eq!(cache.len(), 0);

        cache.insert(
            PathBuf::from("/repo-a"),
            PathBuf::from("/repo-a/.git"),
            stamp.clone(),
            make_snap(250),
        );
        clock.advance(Duration::from_secs(1));
        cache.insert(
            PathBuf::from("/repo-b"),
            PathBuf::from("/repo-b/.git"),
            stamp.clone(),
            make_snap(250),
        );
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.total_bytes(), 500);

        // Inserting repo-c (250 bytes) must evict oldest (/repo-a) to stay <= 500 bytes
        clock.advance(Duration::from_secs(1));
        cache.insert(
            PathBuf::from("/repo-c"),
            PathBuf::from("/repo-c/.git"),
            stamp.clone(),
            make_snap(250),
        );
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.total_bytes(), 500);
        assert!(cache.get(Path::new("/repo-a"), &stamp).is_none());
        assert!(cache.get(Path::new("/repo-b"), &stamp).is_some());
        assert!(cache.get(Path::new("/repo-c"), &stamp).is_some());

        // Global trim_idle clears both snapshot cache and handle pool
        let _ = get_snapshot(root).unwrap().expect("populate global caches");
        let evicted = ref_cache::trim_idle();
        assert!(
            evicted >= 2,
            "expected snapshot + handle evicted, got {evicted}"
        );
        assert_eq!(trim_idle(), 0, "second trim_idle finds caches empty");
    }

    #[test]
    fn fallback_for_reftable_replace_refs_and_legacy_remotes() {
        // 1. Reftable marker delegates to git_cli
        let dir = init_repo();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".git/reftable")).unwrap();
        assert!(
            get_snapshot(root).unwrap().is_none(),
            "reftable repository must return None to delegate to git_cli"
        );
        // Consumer still succeeds via git_cli fallback
        assert_eq!(
            GitReader::current_branch(root.to_str().unwrap())
                .unwrap()
                .as_deref(),
            Some("main")
        );

        // 2. Replace refs delegate to git_cli
        let dir2 = init_repo();
        let root2 = dir2.path();
        let c1 = git(root2, &["rev-parse", "HEAD"]).trim().to_string();
        std::fs::write(root2.join("b.txt"), "b\n").unwrap();
        git(root2, &["add", "b.txt"]);
        git(root2, &["commit", "-q", "-m", "second"]);
        let c2 = git(root2, &["rev-parse", "HEAD"]).trim().to_string();
        git(root2, &["replace", &c2, &c1]);
        assert!(
            get_snapshot(root2).unwrap().is_none(),
            "repository with active replace refs must return None to delegate to git_cli"
        );
        assert_eq!(GitReader::head_id(root2.to_str().unwrap()).unwrap(), c2);

        // 3. Legacy .git/remotes delegates remote resolution to git_cli
        let dir3 = init_repo();
        let root3 = dir3.path();
        std::fs::create_dir_all(root3.join(".git/remotes")).unwrap();
        std::fs::write(
            root3.join(".git/remotes/legacy-origin"),
            "URL: https://example.com/legacy.git\nPull: refs/heads/main:refs/remotes/legacy-origin/main\n",
        )
        .unwrap();
        let snap3 = get_snapshot(root3).unwrap().expect("snapshot built");
        assert!(snap3.has_legacy_remotes);
        assert!(
            snap3.resolve_primary_remote().is_none(),
            "legacy remotes must fall back to git remote"
        );
        let base3 = git_reader::default_base(root3).checked().unwrap();
        let fresh3 = git_reader::compute_default_base(root3).checked().unwrap();
        assert_eq!(base3.remote, fresh3.remote);
        assert!(
            process::spawn_log::spawns_in(root3)
                .iter()
                .any(|argv| argv.iter().any(|a| a == "remote")),
            "legacy remotes must have fallen back to `git remote`"
        );
    }
}

#[cfg(test)]
pub(crate) mod test_counters {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock, PoisonError};

    fn builds() -> &'static Mutex<HashMap<PathBuf, usize>> {
        static BUILDS: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();
        BUILDS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(crate) fn record_snapshot_build(repo: &Path) {
        let key = super::normalize_pool_key(repo);
        let mut map = builds().lock().unwrap_or_else(PoisonError::into_inner);
        *map.entry(key).or_insert(0) += 1;
    }

    pub(crate) fn snapshot_builds_in(repo: &Path) -> usize {
        let key = super::normalize_pool_key(repo);
        let map = builds().lock().unwrap_or_else(PoisonError::into_inner);
        map.get(&key).copied().unwrap_or(0)
    }
}
