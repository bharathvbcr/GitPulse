//! Bounded, trust-gated pool of [`gix::ThreadSafeRepository`] handles.
//!
//! Opening a repository cold via `gix::open` parses config, probes git
//! directories, and allocates ODB/ref-store state on every read. Pooling
//! `ThreadSafeRepository` handles by canonical repository path removes that
//! cold-open penalty while preserving:
//!
//! 1. **Trust admission**: every lookup checks [`repository_trust::require_git_safe`]
//!    and [`engine::process::check_in_process_admission`] before returning a
//!    thread-local [`gix::Repository`]. Trust revocation evicts matching handles
//!    immediately via [`evict_repository`] and [`evict_under_folder`].
//! 2. **Stale-read safety**: each entry records filesystem identities for the
//!    checkout, private git dir, and common dir, plus metadata stamps for local,
//!    worktree, and global config files. `gix`'s file ref store reloads loose
//!    refs and `HEAD` directly on every read and re-stats `packed-refs`
//!    automatically; any config or directory-identity change invalidates the
//!    pooled entry and re-opens it fresh.
//! 3. **Bounded memory**: the pool enforces a hard entry cap ([`MAX_ENTRIES`]),
//!    idle TTL expiry ([`IDLE_TTL`]), and non-blocking eviction from
//!    [`trim_idle`] when the app hibernates.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::engine::process::read_cancel::{self, ReadCancel};
use crate::engine::worktree::{ScanDeadline, DEADLINE_PASSED};
use crate::ipc_error::CommandError;

/// Maximum number of repositories kept open in the process-wide pool.
pub(crate) const MAX_ENTRIES: usize = 64;

/// Maximum idle age before a pooled handle is evicted on next access.
pub(crate) const IDLE_TTL: Duration = Duration::from_secs(300);

/// Result of attempting to borrow a pooled thread-local [`gix::Repository`].
pub(crate) enum PoolLookup {
    /// A trust-checked, admission-checked, fresh thread-local repository handle.
    Ready(Box<gix::Repository>),
    /// Caller should fall back to `git_cli` for the named reason.
    Fallback(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DirIdentity {
    path: PathBuf,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    modified: Option<SystemTime>,
}

impl DirIdentity {
    fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Self {
                path: canonical,
                dev: meta.dev(),
                ino: meta.ino(),
            })
        }
        #[cfg(not(unix))]
        {
            Some(Self {
                path: canonical,
                modified: meta.modified().ok(),
            })
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Self {
                modified: meta.modified().ok(),
                len: meta.len(),
                dev: meta.dev(),
                ino: meta.ino(),
            })
        }
        #[cfg(not(unix))]
        {
            Some(Self {
                modified: meta.modified().ok(),
                len: meta.len(),
            })
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RepoStamp {
    checkout: DirIdentity,
    git_dir: DirIdentity,
    common_dir: DirIdentity,
    local_config: Option<FileStamp>,
    worktree_config: Option<FileStamp>,
    commondir_file: Option<FileStamp>,
    global_config_path: Option<PathBuf>,
    global_config: Option<FileStamp>,
    nosystem: Option<OsString>,
}

impl RepoStamp {
    fn capture(checkout: &Path, git_dir: &Path, common_dir: &Path) -> Option<Self> {
        let global_config_path = resolve_global_config_path();
        let global_config = global_config_path.as_deref().and_then(FileStamp::of);
        Some(Self {
            checkout: DirIdentity::of(checkout)?,
            git_dir: DirIdentity::of(git_dir)?,
            common_dir: DirIdentity::of(common_dir)?,
            local_config: FileStamp::of(&common_dir.join("config")),
            worktree_config: FileStamp::of(&git_dir.join("config.worktree")),
            commondir_file: FileStamp::of(&git_dir.join("commondir")),
            global_config_path,
            global_config,
            nosystem: std::env::var_os("GIT_CONFIG_NOSYSTEM"),
        })
    }
}

fn resolve_global_config_path() -> Option<PathBuf> {
    if let Some(val) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        if val.is_empty() {
            return None;
        }
        return Some(PathBuf::from(val));
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        let candidate = PathBuf::from(xdg).join("git/config");
        if candidate.exists() {
            return Some(candidate);
        }
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".gitconfig"))
}

struct PoolEntry {
    repo: gix::ThreadSafeRepository,
    common_dir: PathBuf,
    stamp: RepoStamp,
    last_used: Instant,
}

struct RepoPool {
    entries: HashMap<PathBuf, PoolEntry>,
    max_entries: usize,
    idle_ttl: Duration,
}

impl RepoPool {
    fn new(max_entries: usize, idle_ttl: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            max_entries: max_entries.max(1),
            idle_ttl,
        }
    }

    fn prune_expired(&mut self, now: Instant) -> usize {
        let before = self.entries.len();
        let ttl = self.idle_ttl;
        self.entries
            .retain(|_, entry| now.saturating_duration_since(entry.last_used) <= ttl);
        before.saturating_sub(self.entries.len())
    }

    fn get_matching(
        &mut self,
        key: &Path,
        stamp: &RepoStamp,
        now: Instant,
    ) -> Option<gix::Repository> {
        let expired = self
            .entries
            .get(key)
            .is_some_and(|e| now.saturating_duration_since(e.last_used) > self.idle_ttl);
        if expired {
            self.entries.remove(key);
            return None;
        }
        let stale = self.entries.get(key).is_some_and(|e| e.stamp != *stamp);
        if stale {
            self.entries.remove(key);
            return None;
        }
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_used = now;
            return Some(entry.repo.to_thread_local());
        }
        None
    }

    fn insert(
        &mut self,
        key: PathBuf,
        common_dir: PathBuf,
        stamp: RepoStamp,
        repo: gix::ThreadSafeRepository,
        now: Instant,
    ) -> gix::Repository {
        self.prune_expired(now);
        if !self.entries.contains_key(&key) && self.entries.len() >= self.max_entries {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest_key);
            }
        }
        let local = repo.to_thread_local();
        self.entries.insert(
            key,
            PoolEntry {
                repo,
                common_dir,
                stamp,
                last_used: now,
            },
        );
        local
    }

    fn clear_and_shrink(&mut self) -> usize {
        let evicted = self.entries.len();
        if evicted > 0 {
            self.entries.clear();
            self.entries.shrink_to_fit();
        }
        evicted
    }

    fn evict_repository(&mut self, repo_path: &Path, common_dir: Option<&Path>) -> usize {
        let canonical_repo = fs::canonicalize(repo_path).ok();
        let canonical_common = common_dir.and_then(|c| fs::canonicalize(c).ok());
        let before = self.entries.len();
        self.entries.retain(|key, entry| {
            if key == repo_path {
                return false;
            }
            if canonical_repo.as_deref() == Some(key.as_path()) {
                return false;
            }
            if let Some(common) = common_dir {
                if entry.common_dir == common || entry.stamp.common_dir.path == common {
                    return false;
                }
            }
            if let Some(common) = canonical_common.as_deref() {
                if entry.common_dir == common || entry.stamp.common_dir.path == common {
                    return false;
                }
            }
            true
        });
        before.saturating_sub(self.entries.len())
    }

    fn evict_under_folder(&mut self, folder: &Path) -> usize {
        let canonical_folder = fs::canonicalize(folder).ok();
        let before = self.entries.len();
        self.entries.retain(|key, entry| {
            let under_raw = key.starts_with(folder)
                || entry.common_dir.starts_with(folder)
                || entry.stamp.common_dir.path.starts_with(folder);
            let under_canon = canonical_folder.as_deref().is_some_and(|canon| {
                key.starts_with(canon)
                    || entry.common_dir.starts_with(canon)
                    || entry.stamp.common_dir.path.starts_with(canon)
            });
            !(under_raw || under_canon)
        });
        before.saturating_sub(self.entries.len())
    }
}

fn pool() -> &'static Mutex<RepoPool> {
    static POOL: OnceLock<Mutex<RepoPool>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(RepoPool::new(MAX_ENTRIES, IDLE_TTL)))
}

/// Evicts all cached `gix` repository handles and shrinks the backing table
/// when idle.
///
/// Non-blocking (`try_lock`) so an active reader is never stalled, matching
/// [`crate::engine::ref_cache::trim_idle`].
pub fn trim_idle() -> usize {
    let Ok(mut guard) = pool().try_lock() else {
        return 0;
    };
    guard.clear_and_shrink()
}

/// Immediately evicts any pooled handle belonging to `repo_path` or its common
/// Git directory (covering all linked worktrees of a revoked repository).
pub(crate) fn evict_repository(repo_path: &Path, common_dir: Option<&Path>) -> usize {
    let mut guard = pool().lock().unwrap_or_else(PoisonError::into_inner);
    guard.evict_repository(repo_path, common_dir)
}

/// Immediately evicts any pooled handle residing inside a revoked trusted
/// folder.
pub(crate) fn evict_under_folder(folder: &Path) -> usize {
    let mut guard = pool().lock().unwrap_or_else(PoisonError::into_inner);
    guard.evict_under_folder(folder)
}

/// Checks whether a git config file is unreadable or contains `include` /
/// `includeIf` directives.
fn config_has_include_or_unreadable(path: &Path) -> Result<bool, ()> {
    match fs::read(path) {
        Ok(bytes) => {
            let Ok(file) = gix::config::File::try_from(gix::bstr::BStr::new(bytes.as_slice()))
            else {
                return Err(());
            };
            let has_include = file.sections().any(|section| {
                let name = section.header().name();
                name.eq_ignore_ascii_case(b"include") || name.eq_ignore_ascii_case(b"includeIf")
            });
            Ok(has_include)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(()),
    }
}

fn has_loose_replace_refs(common_dir: &Path) -> bool {
    let replace_dir = common_dir.join("refs/replace");
    fs::read_dir(replace_dir).is_ok_and(|mut entries| entries.next().is_some())
}

fn has_any_replace_refs(repo: &gix::Repository) -> bool {
    let Ok(platform) = repo.references() else {
        return true;
    };
    let Ok(mut iter) = platform.prefixed("refs/replace/") else {
        return true;
    };
    iter.next().is_some()
}

fn uses_reftable(common_dir: &Path, repo: Option<&gix::Repository>) -> bool {
    if common_dir.join("reftable").exists() {
        return true;
    }
    if let Some(repo) = repo {
        if repo
            .config_snapshot()
            .string("extensions.refStorage")
            .is_some_and(|v| {
                let bytes: &[u8] = v.as_ref();
                bytes.eq_ignore_ascii_case(b"reftable")
            })
        {
            return true;
        }
    }
    false
}

/// Borrows a pooled thread-local [`gix::Repository`] for working-tree status
/// scans (`engine::gix_status`).
///
/// Enforces cancellation, deadline, [`crate::repository_trust::require_git_safe`],
/// and [`crate::engine::process::check_in_process_admission`] on every lookup.
pub(crate) fn open_for_status(
    dir: &Path,
    label: &str,
    deadline: Option<&ScanDeadline>,
) -> Result<PoolLookup, CommandError> {
    open_inner(dir, label, deadline, false)
}

/// Borrows a pooled thread-local [`gix::Repository`] for in-process ref,
/// remote, and worktree reads (`engine::gix_refs`).
///
/// Enforces cancellation, deadline, [`crate::repository_trust::require_git_safe`],
/// [`crate::engine::process::check_in_process_admission`], and declines
/// reftable, `include`/`includeIf`, unreadable config, or replace-ref
/// repositories via [`PoolLookup::Fallback`].
pub(crate) fn open_for_refs(
    dir: &Path,
    label: &str,
    deadline: Option<&ScanDeadline>,
) -> Result<PoolLookup, CommandError> {
    open_inner(dir, label, deadline, true)
}

fn open_inner(
    dir: &Path,
    label: &str,
    deadline: Option<&ScanDeadline>,
    strict_ref_guards: bool,
) -> Result<PoolLookup, CommandError> {
    if read_cancel::current()
        .as_ref()
        .is_some_and(ReadCancel::is_cancelled)
    {
        return Err(read_cancel::cancelled());
    }
    if deadline.is_some_and(ScanDeadline::expired) {
        return Err(DEADLINE_PASSED.to_string().into());
    }

    crate::repository_trust::require_git_safe(dir)?;
    crate::engine::process::check_in_process_admission(label)?;

    #[cfg(test)]
    if crate::engine::process::forced_failure_active() {
        return Ok(PoolLookup::Fallback("forced_spawn_failure"));
    }

    let Ok((private_git_dir, common_dir)) = crate::repository_trust::git_directories(dir) else {
        return Ok(PoolLookup::Fallback("git_directories"));
    };

    if strict_ref_guards {
        if uses_reftable(&common_dir, None) {
            return Ok(PoolLookup::Fallback("reftable"));
        }
        if has_loose_replace_refs(&common_dir) {
            return Ok(PoolLookup::Fallback("replace_refs"));
        }
        match config_has_include_or_unreadable(&common_dir.join("config")) {
            Ok(true) => return Ok(PoolLookup::Fallback("config_include")),
            Err(()) => return Ok(PoolLookup::Fallback("unreadable_config")),
            Ok(false) => {}
        }
        match config_has_include_or_unreadable(&private_git_dir.join("config.worktree")) {
            Ok(true) => return Ok(PoolLookup::Fallback("config_include")),
            Err(()) => return Ok(PoolLookup::Fallback("unreadable_config")),
            Ok(false) => {}
        }
    }

    let Some(stamp) = RepoStamp::capture(dir, &private_git_dir, &common_dir) else {
        return Ok(PoolLookup::Fallback("repo_stamp"));
    };
    let key = stamp.checkout.path.clone();
    let now = Instant::now();

    let hit = {
        let mut guard = pool().lock().unwrap_or_else(PoisonError::into_inner);
        guard.get_matching(&key, &stamp, now)
    };

    let repo = match hit {
        Some(repo) => repo,
        None => {
            let Ok(opened) = gix::open(dir) else {
                return Ok(PoolLookup::Fallback("gix_open"));
            };
            let common_canon = stamp.common_dir.path.clone();
            let mut guard = pool().lock().unwrap_or_else(PoisonError::into_inner);
            guard.insert(key, common_canon, stamp, opened.into_sync(), now)
        }
    };

    if strict_ref_guards {
        if uses_reftable(&common_dir, Some(&repo)) {
            return Ok(PoolLookup::Fallback("reftable"));
        }
        if has_any_replace_refs(&repo) {
            return Ok(PoolLookup::Fallback("replace_refs"));
        }
    }

    Ok(PoolLookup::Ready(Box::new(repo)))
}

#[cfg(test)]
pub(crate) fn pool_len_for_test() -> usize {
    pool()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entries
        .len()
}

#[cfg(test)]
pub(crate) fn clear_for_test() {
    let mut guard = pool().lock().unwrap_or_else(PoisonError::into_inner);
    guard.clear_and_shrink();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{git_in, git_repo};

    #[test]
    fn pool_enforces_bounded_capacity_and_evicts_oldest() {
        let r1 = git_repo();
        let r2 = git_repo();
        let r3 = git_repo();

        let mut p = RepoPool::new(2, Duration::from_secs(300));
        let t0 = Instant::now();

        for (i, dir) in [r1.path(), r2.path(), r3.path()].iter().enumerate() {
            let (git_dir, common_dir) = crate::repository_trust::git_directories(dir).unwrap();
            let stamp = RepoStamp::capture(dir, &git_dir, &common_dir).unwrap();
            let key = stamp.checkout.path.clone();
            let opened = gix::open(dir).unwrap().into_sync();
            let _ = p.insert(
                key,
                stamp.common_dir.path.clone(),
                stamp,
                opened,
                t0 + Duration::from_secs(i as u64),
            );
        }

        assert_eq!(p.entries.len(), 2, "pool must never exceed max_entries");
        let k1 = fs::canonicalize(r1.path()).unwrap();
        let k2 = fs::canonicalize(r2.path()).unwrap();
        let k3 = fs::canonicalize(r3.path()).unwrap();
        assert!(!p.entries.contains_key(&k1), "oldest entry must be evicted");
        assert!(p.entries.contains_key(&k2));
        assert!(p.entries.contains_key(&k3));
    }

    #[test]
    fn pool_evicts_entries_past_idle_ttl() {
        let r1 = git_repo();
        let (git_dir, common_dir) = crate::repository_trust::git_directories(r1.path()).unwrap();
        let stamp = RepoStamp::capture(r1.path(), &git_dir, &common_dir).unwrap();
        let key = stamp.checkout.path.clone();
        let opened = gix::open(r1.path()).unwrap().into_sync();

        let mut p = RepoPool::new(4, Duration::from_secs(10));
        let t0 = Instant::now();
        let _ = p.insert(
            key.clone(),
            stamp.common_dir.path.clone(),
            stamp.clone(),
            opened,
            t0,
        );

        assert!(p
            .get_matching(&key, &stamp, t0 + Duration::from_secs(5))
            .is_some());
        assert!(
            p.get_matching(&key, &stamp, t0 + Duration::from_secs(20))
                .is_none(),
            "entry past idle TTL must be evicted"
        );
        assert_eq!(p.entries.len(), 0);
    }

    #[test]
    fn trim_idle_clears_pooled_entries_and_returns_count() {
        clear_for_test();
        let r1 = git_repo();
        let r2 = git_repo();
        assert!(matches!(
            open_for_refs(r1.path(), "test", None).unwrap(),
            PoolLookup::Ready(_)
        ));
        assert!(matches!(
            open_for_refs(r2.path(), "test", None).unwrap(),
            PoolLookup::Ready(_)
        ));
        assert!(pool_len_for_test() >= 2);

        let evicted = trim_idle();
        assert!(evicted >= 2);
        assert_eq!(trim_idle(), 0);
    }

    #[test]
    fn pooled_handle_reloads_changed_loose_refs_packed_refs_head_and_config() {
        let dir = git_repo();
        let root = dir.path();
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        git_in(root, &["add", "a.txt"]);
        git_in(root, &["commit", "-q", "-m", "first"]);

        let repo1 = match open_for_refs(root, "test", None).unwrap() {
            PoolLookup::Ready(r) => r,
            PoolLookup::Fallback(why) => panic!("unexpected fallback: {why}"),
        };
        let id1 = repo1.head_id().unwrap().to_hex().to_string();

        // Advance HEAD (loose ref change)
        std::fs::write(root.join("a.txt"), "two\n").unwrap();
        git_in(root, &["add", "a.txt"]);
        git_in(root, &["commit", "-q", "-m", "second"]);

        let repo2 = match open_for_refs(root, "test", None).unwrap() {
            PoolLookup::Ready(r) => r,
            PoolLookup::Fallback(why) => panic!("unexpected fallback: {why}"),
        };
        let id2 = repo2.head_id().unwrap().to_hex().to_string();
        assert_ne!(
            id1, id2,
            "pooled handle must observe new commit on loose ref"
        );

        // Pack refs and move branch
        git_in(root, &["branch", "packed-b"]);
        git_in(root, &["pack-refs", "--all"]);
        let repo3 = match open_for_refs(root, "test", None).unwrap() {
            PoolLookup::Ready(r) => r,
            PoolLookup::Fallback(why) => panic!("unexpected fallback: {why}"),
        };
        assert!(repo3
            .try_find_reference("refs/heads/packed-b")
            .unwrap()
            .is_some());

        // Switch HEAD to a new branch
        git_in(root, &["checkout", "-q", "-b", "feature-x"]);
        let repo4 = match open_for_refs(root, "test", None).unwrap() {
            PoolLookup::Ready(r) => r,
            PoolLookup::Fallback(why) => panic!("unexpected fallback: {why}"),
        };
        assert_eq!(
            repo4.head_name().unwrap().unwrap().as_bstr(),
            "refs/heads/feature-x"
        );

        // Mutate .git/config (adding a remote)
        git_in(
            root,
            &[
                "remote",
                "add",
                "upstream",
                "https://example.invalid/repo.git",
            ],
        );
        let repo5 = match open_for_refs(root, "test", None).unwrap() {
            PoolLookup::Ready(r) => r,
            PoolLookup::Fallback(why) => panic!("unexpected fallback: {why}"),
        };
        let remotes: Vec<String> = repo5
            .remote_names()
            .into_iter()
            .map(|n| n.to_string())
            .collect();
        assert!(
            remotes.contains(&"upstream".to_string()),
            "pooled handle must reload config after remote add, got {remotes:?}"
        );
    }

    #[test]
    fn trust_revocation_evicts_and_blocks_pooled_handle_immediately() {
        let dir = git_repo();
        let root = dir.path();
        let path_str = root.to_string_lossy().to_string();

        // Populate pool
        assert!(matches!(
            open_for_refs(root, "test", None).unwrap(),
            PoolLookup::Ready(_)
        ));
        let key = fs::canonicalize(root).unwrap();
        assert!(pool().lock().unwrap().entries.contains_key(&key));

        // Revoke trust
        crate::repository_trust::revoke(&path_str).expect("revoke");

        // Handle must be evicted immediately
        assert!(
            !pool().lock().unwrap().entries.contains_key(&key),
            "revocation must evict pooled handle immediately"
        );

        // Subsequent lookup must be refused by require_git_safe
        let err = open_for_refs(root, "test", None)
            .err()
            .expect("lookup after revocation must fail");
        assert!(
            err.message().contains(crate::repository_trust::REQUIRED),
            "expected trust required error, got: {}",
            err.message()
        );
    }

    #[test]
    fn config_include_and_reftable_and_replace_refs_trigger_fallback() {
        let dir = git_repo();
        let root = dir.path();
        std::fs::write(root.join("f.txt"), "hi\n").unwrap();
        git_in(root, &["add", "f.txt"]);
        git_in(root, &["commit", "-q", "-m", "init"]);

        // 1. config include
        let inc_repo = git_repo();
        git_in(
            inc_repo.path(),
            &["config", "--local", "include.path", "/dev/null"],
        );
        match open_for_refs(inc_repo.path(), "test", None).unwrap() {
            PoolLookup::Fallback(reason) => assert_eq!(reason, "config_include"),
            PoolLookup::Ready(_) => panic!("expected config_include fallback"),
        }

        // 2. reftable marker
        let rt_repo = git_repo();
        fs::create_dir_all(rt_repo.path().join(".git/reftable")).unwrap();
        match open_for_refs(rt_repo.path(), "test", None).unwrap() {
            PoolLookup::Fallback(reason) => assert_eq!(reason, "reftable"),
            PoolLookup::Ready(_) => panic!("expected reftable fallback"),
        }

        // 3. replace refs
        let oid = crate::engine::git_cli::git_text(root, &["rev-parse", "HEAD"]).unwrap();
        let oid = oid.trim();
        git_in(root, &["update-ref", &format!("refs/replace/{oid}"), oid]);
        match open_for_refs(root, "test", None).unwrap() {
            PoolLookup::Fallback(reason) => assert_eq!(reason, "replace_refs"),
            PoolLookup::Ready(_) => panic!("expected replace_refs fallback"),
        }
    }
}
