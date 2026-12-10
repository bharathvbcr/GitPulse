//! Bounded pool of warm [`gix::ThreadSafeRepository`] handles.
//!
//! Opening a repository cold with `gix::open(dir)` parses git config, probes
//! extensions, and initializes the object/ref stores on every call. Keeping a
//! small LRU pool of [`gix::ThreadSafeRepository`] handles keyed by canonical
//! checkout path avoids repeated cold opens across status scans, `HEAD`
//! resolution, and worktree enumeration, while returning a cheap thread-local
//! [`gix::Repository`] handle via [`gix::ThreadSafeRepository::to_thread_local`].
//!
//! # Invariants
//!
//! - **Trust boundary:** Every lookup calls [`crate::repository_trust::require_git_safe`]
//!   before returning a cached or newly opened handle. A refused path is also
//!   evicted immediately so no handle outlives a revocation.
//! - **Admission boundary:** Every lookup calls
//!   [`crate::engine::process::check_in_process_admission`] so host-load shedding
//!   applies identically to pooled in-process reads.
//! - **Config freshness:** Cached entries record a lightweight stat stamp of
//!   `common_dir/config` (and `git_dir/config.worktree` when present) so any
//!   `git config` edit invalidates the entry and triggers a fresh open.
//! - **Bounded memory:** Pool size is capped at [`MAX_POOLED_REPOS`] with LRU
//!   eviction, and [`trim_idle`] clears the pool when the app hibernates.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

use crate::engine::process;
use crate::ipc_error::CommandError;
use crate::repository_trust;

/// Maximum number of warm `gix::ThreadSafeRepository` handles kept in the
/// process-wide pool. Sized to cover typical multi-worktree workspaces
/// (matching the 32-watch cap) while keeping idle memory and open descriptors
/// bounded.
const MAX_POOLED_REPOS: usize = 32;

/// Lightweight filesystem stamp for a single config file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    fn read(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Self {
                len: meta.len(),
                modified: meta.modified().ok(),
                dev: meta.dev(),
                ino: meta.ino(),
            })
        }
        #[cfg(not(unix))]
        {
            Some(Self {
                len: meta.len(),
                modified: meta.modified().ok(),
            })
        }
    }
}

/// Config-file stamp checked on every pool hit so `git config` edits or
/// repository replacement never serve a stale `gix::ThreadSafeRepository`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ConfigStamp {
    common_config_path: PathBuf,
    common_config: Option<FileStamp>,
    worktree_config_path: PathBuf,
    worktree_config: Option<FileStamp>,
}

impl ConfigStamp {
    fn capture(common_dir: &Path, git_dir: &Path) -> Self {
        let common_config_path = common_dir.join("config");
        let worktree_config_path = git_dir.join("config.worktree");
        Self {
            common_config: FileStamp::read(&common_config_path),
            worktree_config: FileStamp::read(&worktree_config_path),
            common_config_path,
            worktree_config_path,
        }
    }

    fn is_fresh(&self) -> bool {
        FileStamp::read(&self.common_config_path) == self.common_config
            && FileStamp::read(&self.worktree_config_path) == self.worktree_config
    }
}

struct PooledEntry {
    repo: gix::ThreadSafeRepository,
    common_dir: PathBuf,
    config_stamp: ConfigStamp,
    last_used_seq: u64,
}

struct PoolState {
    entries: HashMap<PathBuf, PooledEntry>,
    next_seq: u64,
}

impl PoolState {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            next_seq: 0,
        }
    }

    fn bump_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.wrapping_add(1);
        self.next_seq
    }
}

struct GixPool {
    capacity: usize,
    state: Mutex<PoolState>,
}

impl GixPool {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            state: Mutex::new(PoolState::new()),
        }
    }

    fn canonical_key(dir: &Path) -> PathBuf {
        process::canonicalize_plain(dir).unwrap_or_else(|_| dir.to_path_buf())
    }

    fn open(
        &self,
        dir: &Path,
        admission_label: &str,
    ) -> Result<Option<gix::Repository>, CommandError> {
        if let Err(err) = repository_trust::require_git_safe(dir) {
            self.evict_path(dir);
            return Err(err);
        }
        process::check_in_process_admission(admission_label)?;
        #[cfg(test)]
        if process::forced_failure_active() {
            return Ok(None);
        }

        let key = Self::canonical_key(dir);

        // Fast path: warm handle hit with fresh config stamp.
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let hit = state.entries.get(&key).map(|e| e.config_stamp.is_fresh());
            match hit {
                Some(true) => {
                    let seq = state.bump_seq();
                    if let Some(entry) = state.entries.get_mut(&key) {
                        entry.last_used_seq = seq;
                        return Ok(Some(entry.repo.to_thread_local()));
                    }
                }
                Some(false) => {
                    state.entries.remove(&key);
                }
                None => {}
            }
        }

        // Cold open outside the pool lock so concurrent readers are never blocked
        // on filesystem I/O.
        let Ok(thread_safe) = gix::ThreadSafeRepository::open(&key) else {
            return Ok(None);
        };
        let local = thread_safe.to_thread_local();
        let git_dir = local.git_dir().to_path_buf();
        let common_dir = Self::canonical_key(local.common_dir());
        let config_stamp = ConfigStamp::capture(&common_dir, &git_dir);

        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !state.entries.contains_key(&key) && state.entries.len() >= self.capacity {
                if let Some(oldest_key) = state
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_used_seq)
                    .map(|(k, _)| k.clone())
                {
                    state.entries.remove(&oldest_key);
                }
            }
            let seq = state.bump_seq();
            state.entries.insert(
                key,
                PooledEntry {
                    repo: thread_safe,
                    common_dir,
                    config_stamp,
                    last_used_seq: seq,
                },
            );
        }

        Ok(Some(local))
    }

    fn evict_path(&self, dir: &Path) {
        let key = Self::canonical_key(dir);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.entries.remove(&key);
        if key != dir {
            state.entries.remove(dir);
        }
    }

    fn evict_repository(&self, common_dir: Option<&Path>, checkout: &Path) {
        let canonical_checkout = Self::canonical_key(checkout);
        let canonical_common = common_dir.map(Self::canonical_key);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.entries.retain(|key, entry| {
            let matches_checkout = key == checkout || key == &canonical_checkout;
            let matches_common = canonical_common
                .as_deref()
                .is_some_and(|c| entry.common_dir == c)
                || common_dir.is_some_and(|c| entry.common_dir == c);
            !matches_checkout && !matches_common
        });
    }

    fn evict_all(&self) -> usize {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let evicted = state.entries.len();
        if evicted > 0 {
            state.entries.clear();
            state.entries.shrink_to_fit();
        }
        evicted
    }

    fn trim_idle(&self) -> usize {
        let Ok(mut state) = self.state.try_lock() else {
            return 0;
        };
        let evicted = state.entries.len();
        if evicted > 0 {
            state.entries.clear();
            state.entries.shrink_to_fit();
        }
        evicted
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .len()
    }

    #[cfg(test)]
    fn contains(&self, dir: &Path) -> bool {
        let key = Self::canonical_key(dir);
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .contains_key(&key)
    }
}

fn global_pool() -> &'static GixPool {
    static POOL: OnceLock<GixPool> = OnceLock::new();
    POOL.get_or_init(|| GixPool::with_capacity(MAX_POOLED_REPOS))
}

/// Borrows a warm thread-local [`gix::Repository`] for `dir` after enforcing
/// [`repository_trust::require_git_safe`] and
/// [`process::check_in_process_admission`].
///
/// Returns:
/// - `Ok(Some(repo))` when trust and admission pass and `gix` opened `dir`.
/// - `Ok(None)` when trust and admission pass but `gix` cannot open `dir`
///   (e.g., reftable or unsupported extension), signalling the caller to fall
///   back to `git_cli`.
/// - `Err(err)` when trust or host-load admission refuses the read.
pub(crate) fn open(
    dir: &Path,
    admission_label: &str,
) -> Result<Option<gix::Repository>, CommandError> {
    global_pool().open(dir, admission_label)
}

/// Evicts all pooled handles belonging to a revoked repository (both the
/// revoked checkout and any sibling linked worktrees sharing `common_dir`).
pub(crate) fn evict_repository(common_dir: Option<&Path>, checkout: &Path) {
    global_pool().evict_repository(common_dir, checkout);
}

/// Evicts all pooled handles (called when a trusted folder is revoked so no
/// handle granted through that folder stays cached).
pub(crate) fn evict_all() -> usize {
    global_pool().evict_all()
}

/// Evicts cached `gix` handles and shrinks the backing map when idle.
///
/// Non-blocking (`try_lock`) so an active reader is never stalled, and returns
/// the number of handles evicted.
pub fn trim_idle() -> usize {
    global_pool().trim_idle()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{git_in, git_repo};

    #[test]
    fn pool_enforces_bounded_capacity_with_lru_eviction() {
        let pool = GixPool::with_capacity(2);
        let r1 = git_repo();
        let r2 = git_repo();
        let r3 = git_repo();

        assert!(pool.open(r1.path(), "test").unwrap().is_some());
        assert!(pool.open(r2.path(), "test").unwrap().is_some());
        assert_eq!(pool.len(), 2);

        // Touch r1 so r2 becomes the least-recently-used entry.
        assert!(pool.open(r1.path(), "test").unwrap().is_some());
        assert!(pool.open(r3.path(), "test").unwrap().is_some());
        assert_eq!(pool.len(), 2);
        assert!(pool.contains(r1.path()), "r1 was recently used");
        assert!(!pool.contains(r2.path()), "r2 should have been LRU-evicted");
        assert!(pool.contains(r3.path()), "r3 was just inserted");
    }

    #[test]
    fn trim_idle_evicts_cached_handles_and_returns_count() {
        let pool = GixPool::with_capacity(4);
        let r1 = git_repo();
        let r2 = git_repo();

        assert!(pool.open(r1.path(), "test").unwrap().is_some());
        assert!(pool.open(r2.path(), "test").unwrap().is_some());
        assert_eq!(pool.len(), 2);

        assert_eq!(pool.trim_idle(), 2);
        assert_eq!(pool.len(), 0);
        assert_eq!(pool.trim_idle(), 0, "second trim finds pool empty");
    }

    #[test]
    fn config_change_invalidates_cached_handle() {
        let pool = GixPool::with_capacity(4);
        let dir = git_repo();

        let repo = pool.open(dir.path(), "test").unwrap().expect("open");
        assert_ne!(
            repo.config_snapshot().boolean("core.splitIndex"),
            Some(true)
        );

        git_in(
            dir.path(),
            &["config", "--local", "core.splitIndex", "true"],
        );

        let refreshed = pool.open(dir.path(), "test").unwrap().expect("reopen");
        assert_eq!(
            refreshed.config_snapshot().boolean("core.splitIndex"),
            Some(true),
            "pool must observe .git/config changes instead of serving stale config"
        );
    }

    #[test]
    fn trust_revocation_evicts_and_immediately_refuses_access() {
        let dir = git_repo();
        let path_str = dir.path().to_str().expect("utf8 path");

        // Warm the global pool for this trusted repository.
        assert!(
            open(dir.path(), "test").unwrap().is_some(),
            "trusted repo should open cleanly"
        );
        assert!(global_pool().contains(dir.path()));

        // Revoke trust: cached entry must be evicted and the next lookup must
        // refuse with REPOSITORY_TRUST_REQUIRED.
        repository_trust::revoke(path_str).expect("revoke trust");
        assert!(
            !global_pool().contains(dir.path()),
            "revocation must evict cached gix handle"
        );

        let err = open(dir.path(), "test").expect_err("revoked repo must be refused");
        assert!(
            err.message().contains(repository_trust::REQUIRED),
            "expected trust refusal, got: {err:?}"
        );
        assert!(!global_pool().contains(dir.path()));
    }

    #[test]
    fn admission_shedding_refuses_pooled_access() {
        let dir = git_repo();
        assert!(open(dir.path(), "test").unwrap().is_some());

        let err = process::with_forced_deferral(|| open(dir.path(), "git status"))
            .expect_err("shed admission must refuse pooled read");
        assert!(
            process::is_deferred_under_load(err.message()),
            "expected deferral error, got: {err:?}"
        );
    }

    fn git_cli_symbolic_ref(repo: &Path, refname: &str) -> Option<String> {
        let run = crate::engine::git_cli::git_captured(repo, &["symbolic-ref", "--quiet", refname])
            .expect("git symbolic-ref");
        match run.status_code {
            0 => {
                let s = String::from_utf8_lossy(&run.stdout).trim().to_string();
                (!s.is_empty()).then_some(s)
            }
            1 => None,
            code => panic!(
                "unexpected git symbolic-ref exit {code}: {}",
                String::from_utf8_lossy(&run.stderr)
            ),
        }
    }

    fn git_cli_rev_parse_head(repo: &Path) -> String {
        crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .expect("git rev-parse HEAD")
            .trim()
            .to_string()
    }

    #[test]
    fn head_resolution_parity_across_born_unborn_detached_and_remote_symrefs() {
        use crate::engine::git_reader::{
            head_branch_cached, head_id_in_process, head_is_unborn, symbolic_ref_target, GitReader,
        };

        let dir = git_repo();
        let root = dir.path();
        let root_str = root.to_str().expect("utf8");

        // 1. Unborn HEAD (freshly initialized repo, no commits).
        assert_eq!(
            symbolic_ref_target(root, "HEAD").unwrap(),
            git_cli_symbolic_ref(root, "HEAD")
        );
        assert_eq!(
            symbolic_ref_target(root, "HEAD").unwrap().as_deref(),
            Some("refs/heads/main")
        );
        assert_eq!(head_branch_cached(root).unwrap().as_deref(), Some("main"));
        assert!(head_is_unborn(
            root,
            "fatal: ambiguous argument 'HEAD': unknown revision"
        ));
        assert!(GitReader::head_id(root_str).is_err());

        // 2. Born branch with a commit and a tag of the same name (`main`).
        std::fs::write(root.join("file.txt"), "hello\n").unwrap();
        git_in(root, &["add", "file.txt"]);
        git_in(root, &["commit", "-q", "-m", "initial"]);
        git_in(root, &["tag", "main"]);

        let cli_head = git_cli_rev_parse_head(root);
        assert_eq!(
            symbolic_ref_target(root, "HEAD").unwrap(),
            git_cli_symbolic_ref(root, "HEAD")
        );
        assert_eq!(head_branch_cached(root).unwrap().as_deref(), Some("main"));
        assert_eq!(
            head_id_in_process(root).unwrap().as_deref(),
            Some(cli_head.as_str())
        );
        assert_eq!(GitReader::head_id(root_str).unwrap(), cli_head);
        assert!(!head_is_unborn(
            root,
            "fatal: ambiguous argument 'HEAD': unknown revision"
        ));

        // Absent remote HEAD symref matches exit 1 -> Ok(None).
        assert_eq!(
            symbolic_ref_target(root, "refs/remotes/origin/HEAD").unwrap(),
            git_cli_symbolic_ref(root, "refs/remotes/origin/HEAD")
        );
        assert_eq!(
            symbolic_ref_target(root, "refs/remotes/origin/HEAD").unwrap(),
            None
        );

        // Present remote HEAD symref matches exit 0 -> Ok(Some(...)).
        git_in(
            root,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        assert_eq!(
            symbolic_ref_target(root, "refs/remotes/origin/HEAD").unwrap(),
            git_cli_symbolic_ref(root, "refs/remotes/origin/HEAD")
        );
        assert_eq!(
            symbolic_ref_target(root, "refs/remotes/origin/HEAD")
                .unwrap()
                .as_deref(),
            Some("refs/remotes/origin/main")
        );

        // 3. Detached HEAD.
        git_in(root, &["checkout", "-q", "--detach", "HEAD"]);
        assert_eq!(
            symbolic_ref_target(root, "HEAD").unwrap(),
            git_cli_symbolic_ref(root, "HEAD")
        );
        assert_eq!(symbolic_ref_target(root, "HEAD").unwrap(), None);
        assert_eq!(head_branch_cached(root).unwrap(), None);
        assert_eq!(
            head_id_in_process(root).unwrap().as_deref(),
            Some(cli_head.as_str())
        );
        assert_eq!(GitReader::head_id(root_str).unwrap(), cli_head);
        assert!(!head_is_unborn(
            root,
            "fatal: ambiguous argument 'HEAD': unknown revision"
        ));

        // Graph detached HEAD decoration resolves the same commit id.
        let listing =
            crate::graph::refs::list_ref_decorations(root_str, crate::graph::RefScope::All)
                .expect("list_ref_decorations");
        let head_chip = listing
            .decorations
            .iter()
            .find(|d| d.kind == crate::graph::refs::RefKind::Head)
            .expect("detached HEAD decoration");
        assert_eq!(head_chip.commit_id, cli_head);
        assert!(head_chip.is_head);

        // 4. Verify zero git subprocess spawns on standard warm-pool HEAD reads.
        let ((), labels) = process::spawn_labels_during(|| {
            assert_eq!(symbolic_ref_target(root, "HEAD").unwrap(), None);
            assert_eq!(head_branch_cached(root).unwrap(), None);
            assert_eq!(GitReader::head_id(root_str).unwrap(), cli_head);
        });
        assert!(
            labels.is_empty(),
            "HEAD fast paths should not spawn git on a standard repo, saw: {labels:?}"
        );
    }

    #[test]
    fn worktree_entries_parity_across_linked_detached_locked_prunable_and_bare() {
        use crate::engine::worktree::{read_worktree_entries, read_worktree_entries_cli};

        // 1. Unborn main repo.
        let unborn = git_repo();
        assert_eq!(
            read_worktree_entries(unborn.path()).unwrap(),
            read_worktree_entries_cli(unborn.path()).unwrap(),
            "unborn main repo parity"
        );

        // 2. Main repo + linked branch + detached + locked + prunable + locked-deleted.
        let dir = git_repo();
        let main_path = dir.path();
        std::fs::write(main_path.join("seed.txt"), "seed\n").unwrap();
        git_in(main_path, &["add", "seed.txt"]);
        git_in(main_path, &["commit", "-q", "-m", "seed"]);

        let wt_root = tempfile::tempdir().expect("wt tempdir");
        let wt_branch = wt_root.path().join("wt-branch");
        let wt_detached = wt_root.path().join("wt-detached");
        let wt_locked = wt_root.path().join("wt-locked");
        let wt_prunable = wt_root.path().join("wt-prunable");
        let wt_locked_gone = wt_root.path().join("wt-locked-gone");

        git_in(
            main_path,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/a",
                wt_branch.to_str().unwrap(),
            ],
        );
        git_in(
            main_path,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                wt_detached.to_str().unwrap(),
            ],
        );
        git_in(
            main_path,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/locked",
                wt_locked.to_str().unwrap(),
            ],
        );
        git_in(
            main_path,
            &[
                "worktree",
                "lock",
                "--reason",
                "pinned",
                wt_locked.to_str().unwrap(),
            ],
        );
        git_in(
            main_path,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/prunable",
                wt_prunable.to_str().unwrap(),
            ],
        );
        std::fs::remove_dir_all(&wt_prunable).unwrap();

        git_in(
            main_path,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/locked-gone",
                wt_locked_gone.to_str().unwrap(),
            ],
        );
        git_in(
            main_path,
            &["worktree", "lock", wt_locked_gone.to_str().unwrap()],
        );
        std::fs::remove_dir_all(&wt_locked_gone).unwrap();

        let from_main_gix = read_worktree_entries(main_path).unwrap();
        let from_main_cli = read_worktree_entries_cli(main_path).unwrap();
        assert_eq!(
            from_main_gix, from_main_cli,
            "parity when queried from main"
        );

        // Also check when queried from a linked worktree.
        let from_linked_gix = read_worktree_entries(&wt_branch).unwrap();
        let from_linked_cli = read_worktree_entries_cli(&wt_branch).unwrap();
        assert_eq!(
            from_linked_gix, from_linked_cli,
            "parity when queried from linked worktree"
        );

        // Verify zero git spawns for read_worktree_entries on standard repo.
        let ((), labels) = process::spawn_labels_during(|| {
            let entries = read_worktree_entries(main_path).unwrap();
            assert_eq!(entries.len(), 6);
        });
        assert!(
            labels.is_empty(),
            "read_worktree_entries should not spawn git on a standard repo, saw: {labels:?}"
        );

        // 3. Bare repository with a linked worktree.
        let bare_dir = tempfile::tempdir().expect("bare tempdir");
        let bare_path = bare_dir.path().join("repo.git");
        git_in(
            main_path,
            &[
                "clone",
                "--bare",
                "-q",
                main_path.to_str().unwrap(),
                bare_path.to_str().unwrap(),
            ],
        );
        crate::test_support::trust_repo(&bare_path);
        let bare_wt = bare_dir.path().join("linked-from-bare");
        git_in(
            &bare_path,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "bare-feat",
                bare_wt.to_str().unwrap(),
            ],
        );

        let bare_gix = read_worktree_entries(&bare_path).unwrap();
        let bare_cli = read_worktree_entries_cli(&bare_path).unwrap();
        assert_eq!(
            bare_gix, bare_cli,
            "bare repository + linked worktree parity"
        );
        assert!(bare_gix[0].is_bare);
        assert_eq!(bare_gix[1].branch.as_deref(), Some("bare-feat"));
    }
}
