//! Per-repository single-writer ref transaction coordinator.
//!
//! Serializes shared ref mutations per repository (keyed by `resolve_git_common_dir`)
//! behind a single coordinator that owns `$GIT_COMMON_DIR/gitpulse/mutation.lock`
//! for cross-process safety while batching compatible concurrent ref updates into
//! atomic `git update-ref --stdin -z` transactions with compare-and-swap old-OID
//! checks.
//!
//! When a batched transaction fails (for example, one caller supplied a stale
//! old-OID), the coordinator isolates and retries non-conflicting sibling updates
//! via binary splitting so valid updates still commit and each conflicting caller
//! receives its exact Git conflict error.

use crate::engine::git_cli::{git_with_stdin, resolve_git_common_dir};
use crate::engine::git_writer::{repo_mutation_lock, RepoMutationLock};
use crate::ipc_error::CommandError;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

/// How long an idle per-repository writer worker waits before exiting cleanly.
/// A new worker is spawned automatically when the next request arrives.
const WORKER_IDLE_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum number of compatible ref updates coalesced into one `update-ref --stdin`
/// transaction so individual lock holds remain bounded.
const MAX_BATCH_SIZE: usize = 128;

/// Maximum number of idle coordinators retained in the process registry.
const MAX_COORDINATOR_ENTRIES: usize = 64;

/// A single ref mutation to execute inside `git update-ref --stdin -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefUpdateOp {
    /// Update `refname` to `new_oid`, optionally checking compare-and-swap `old_oid`.
    /// Passing `old_oid: Some(zero_oid)` asserts the ref does not yet exist.
    Update {
        refname: String,
        new_oid: String,
        old_oid: Option<String>,
    },
    /// Atomically create `refname` pointing at `new_oid`, failing if `refname` already exists.
    Create { refname: String, new_oid: String },
    /// Delete `refname`, optionally checking compare-and-swap `old_oid`.
    Delete {
        refname: String,
        old_oid: Option<String>,
    },
}

impl RefUpdateOp {
    /// The full refname targeted by this operation.
    pub fn refname(&self) -> &str {
        match self {
            Self::Update { refname, .. }
            | Self::Create { refname, .. }
            | Self::Delete { refname, .. } => refname,
        }
    }

    /// Appends the `-z` (NUL-terminated) `git update-ref --stdin -z` record for this op.
    fn write_stdin_z(&self, out: &mut Vec<u8>) {
        match self {
            Self::Update {
                refname,
                new_oid,
                old_oid,
            } => {
                out.extend_from_slice(b"update ");
                out.extend_from_slice(refname.as_bytes());
                out.push(0);
                out.extend_from_slice(new_oid.as_bytes());
                out.push(0);
                if let Some(old) = old_oid {
                    out.extend_from_slice(old.as_bytes());
                }
                out.push(0);
            }
            Self::Create { refname, new_oid } => {
                out.extend_from_slice(b"create ");
                out.extend_from_slice(refname.as_bytes());
                out.push(0);
                out.extend_from_slice(new_oid.as_bytes());
                out.push(0);
            }
            Self::Delete { refname, old_oid } => {
                out.extend_from_slice(b"delete ");
                out.extend_from_slice(refname.as_bytes());
                out.push(0);
                if let Some(old) = old_oid {
                    out.extend_from_slice(old.as_bytes());
                }
                out.push(0);
            }
        }
    }
}

struct RefUpdateRequest {
    repo_dir: PathBuf,
    op: RefUpdateOp,
    reply: mpsc::SyncSender<Result<(), CommandError>>,
}

type ExclusiveTask = Box<dyn FnOnce() + Send + 'static>;

enum WriterTask {
    /// A single ref update that can be coalesced with adjacent compatible ref updates.
    Ref(RefUpdateRequest),
    /// An explicit batch of ref updates submitted together as one transaction.
    RefBatch(Vec<RefUpdateRequest>),
    /// An exclusive shared-repository mutation (e.g. worktree registration).
    Exclusive(ExclusiveTask),
}

struct QueueState {
    tasks: VecDeque<WriterTask>,
    worker_running: bool,
}

/// Per-repository single-writer coordinator keyed by `resolve_git_common_dir`.
///
/// Owns coordinated access to the repository's `RepoMutationLock`
/// (`$GIT_COMMON_DIR/gitpulse/mutation.lock`) for ref batches, exclusive shared
/// mutations, and low-priority compaction slices.
pub struct RepoWriterCoordinator {
    common_dir: PathBuf,
    repo_lock: Arc<RepoMutationLock>,
    queue: Mutex<QueueState>,
    notify: Condvar,
}

impl RepoWriterCoordinator {
    fn new(common_dir: PathBuf, repo_lock: Arc<RepoMutationLock>) -> Self {
        Self {
            common_dir,
            repo_lock,
            queue: Mutex::new(QueueState {
                tasks: VecDeque::new(),
                worker_running: false,
            }),
            notify: Condvar::new(),
        }
    }

    /// Returns the canonical common git dir (or fallback repo path) keying this coordinator.
    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }

    /// Returns true if any ref or exclusive tasks are currently waiting in the queue.
    pub fn has_pending_writes(&self) -> bool {
        let state = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !state.tasks.is_empty()
    }

    /// Enqueues a single ref update onto the repository's single-writer queue and
    /// blocks until its transaction commits (or returns its isolated error).
    pub fn submit_ref_update(
        self: &Arc<Self>,
        repo_dir: &Path,
        op: RefUpdateOp,
    ) -> Result<(), CommandError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.enqueue(WriterTask::Ref(RefUpdateRequest {
            repo_dir: repo_dir.to_path_buf(),
            op,
            reply: tx,
        }));
        rx.recv().map_err(|_| {
            CommandError::from("ref writer worker exited before replying to ref update")
        })?
    }

    /// Submits a batch of ref updates together in one atomic `git update-ref --stdin -z`
    /// transaction. If any update conflicts, valid siblings are isolated and committed
    /// while conflicting items receive their individual errors.
    pub fn submit_ref_batch(
        self: &Arc<Self>,
        repo_dir: &Path,
        ops: Vec<RefUpdateOp>,
    ) -> Vec<Result<(), CommandError>> {
        if ops.is_empty() {
            return Vec::new();
        }
        let mut receivers = Vec::with_capacity(ops.len());
        let mut requests = Vec::with_capacity(ops.len());
        for op in ops {
            let (tx, rx) = mpsc::sync_channel(1);
            receivers.push(rx);
            requests.push(RefUpdateRequest {
                repo_dir: repo_dir.to_path_buf(),
                op,
                reply: tx,
            });
        }
        self.enqueue(WriterTask::RefBatch(requests));
        receivers
            .into_iter()
            .map(|rx| {
                rx.recv().map_err(|_| {
                    CommandError::from("ref writer worker exited before replying to ref batch")
                })?
            })
            .collect()
    }

    /// Runs an exclusive shared-repository mutation on the coordinator turn while
    /// holding `$GIT_COMMON_DIR/gitpulse/mutation.lock`.
    pub fn run_exclusive<T, F>(self: &Arc<Self>, f: F) -> Result<T, CommandError>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, CommandError> + Send + 'static,
    {
        let (tx, rx) = mpsc::sync_channel(1);
        self.enqueue(WriterTask::Exclusive(Box::new(move || {
            let _ = tx.send(f());
        })));
        rx.recv().map_err(|_| {
            CommandError::from("ref writer worker exited before replying to exclusive mutation")
        })?
    }

    /// Runs a low-priority maintenance slice only when no ref writes are pending and
    /// `$GIT_COMMON_DIR/gitpulse/mutation.lock` is immediately available.
    ///
    /// Returns `None` if the writer queue is busy so active agent ref batches are
    /// never stalled by background compaction.
    pub fn try_run_maintenance<T, F>(&self, f: F) -> Option<Result<T, CommandError>>
    where
        F: FnOnce() -> Result<T, CommandError>,
    {
        if self.has_pending_writes() {
            return None;
        }
        let _guard = match self.repo_lock.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(poison)) => poison.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        if self.has_pending_writes() {
            return None;
        }
        Some(f())
    }

    fn enqueue(self: &Arc<Self>, task: WriterTask) {
        let mut state = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.tasks.push_back(task);
        if !state.worker_running {
            state.worker_running = true;
            let coordinator = Arc::clone(self);
            let spawn_result = std::thread::Builder::new()
                .name("waylode-ref-writer".to_string())
                .spawn(move || coordinator.worker_loop());
            if spawn_result.is_err() {
                // Fall back to draining inline if the OS refuses thread creation.
                state.worker_running = false;
                drop(state);
                self.drain_once_inline();
                return;
            }
        }
        self.notify.notify_one();
    }

    fn drain_once_inline(&self) {
        let next = {
            let mut state = self
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.pop_next_unit(&mut state)
        };
        if let Some(unit) = next {
            self.execute_unit(unit);
        }
    }

    fn worker_loop(self: Arc<Self>) {
        loop {
            let unit = {
                let mut state = self
                    .queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                while state.tasks.is_empty() {
                    let (next_state, wait_res) = self
                        .notify
                        .wait_timeout(state, WORKER_IDLE_TIMEOUT)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state = next_state;
                    if state.tasks.is_empty() && wait_res.timed_out() {
                        state.worker_running = false;
                        return;
                    }
                }
                self.pop_next_unit(&mut state)
            };
            if let Some(unit) = unit {
                self.execute_unit(unit);
            }
        }
    }

    fn pop_next_unit(&self, state: &mut QueueState) -> Option<WorkUnit> {
        match state.tasks.pop_front()? {
            WriterTask::Exclusive(task) => Some(WorkUnit::Exclusive(task)),
            WriterTask::RefBatch(requests) => {
                // Split into sub-batches only if duplicate refnames appear within the batch.
                let mut batch = Vec::with_capacity(requests.len());
                let mut seen_refs = HashSet::new();
                let mut remainder = Vec::new();
                for req in requests {
                    if !remainder.is_empty() || !seen_refs.insert(req.op.refname().to_string()) {
                        remainder.push(req);
                    } else {
                        batch.push(req);
                    }
                }
                if !remainder.is_empty() {
                    state.tasks.push_front(WriterTask::RefBatch(remainder));
                }
                Some(WorkUnit::RefBatch(batch))
            }
            WriterTask::Ref(first) => {
                let mut batch = Vec::with_capacity(8);
                let mut seen_refs = HashSet::new();
                seen_refs.insert(first.op.refname().to_string());
                batch.push(first);

                // Coalesce all currently queued compatible Ref tasks into one atomic batch.
                while batch.len() < MAX_BATCH_SIZE {
                    let can_coalesce = match state.tasks.front() {
                        Some(WriterTask::Ref(next)) => !seen_refs.contains(next.op.refname()),
                        _ => false,
                    };
                    if !can_coalesce {
                        break;
                    }
                    if let Some(WriterTask::Ref(next)) = state.tasks.pop_front() {
                        seen_refs.insert(next.op.refname().to_string());
                        batch.push(next);
                    }
                }
                Some(WorkUnit::RefBatch(batch))
            }
        }
    }

    fn execute_unit(&self, unit: WorkUnit) {
        let _guard = self
            .repo_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match unit {
            WorkUnit::Exclusive(task) => task(),
            WorkUnit::RefBatch(batch) => execute_ref_batch(batch),
        }
    }
}

enum WorkUnit {
    RefBatch(Vec<RefUpdateRequest>),
    Exclusive(ExclusiveTask),
}

/// Executes a batch of ref updates atomically via `git update-ref --stdin -z`.
///
/// If a multi-item batch fails (e.g. one caller supplied a stale old-OID), Git's
/// atomic transaction rolls back the entire batch; we then binary-split the batch
/// so all non-conflicting sibling updates commit cleanly and each conflicting
/// caller receives its exact Git error.
fn execute_ref_batch(batch: Vec<RefUpdateRequest>) {
    if batch.is_empty() {
        return;
    }
    let repo_dir = batch[0].repo_dir.clone();
    match run_update_ref_stdin(&repo_dir, &batch) {
        Ok(()) => {
            for req in batch {
                let _ = req.reply.send(Ok(()));
            }
        }
        Err(err) if batch.len() == 1 => {
            if let Some(req) = batch.into_iter().next() {
                let _ = req.reply.send(Err(err));
            }
        }
        Err(_) => {
            let mid = batch.len() / 2;
            let mut left = batch;
            let right = left.split_off(mid);
            execute_ref_batch(left);
            execute_ref_batch(right);
        }
    }
}

fn run_update_ref_stdin(repo_dir: &Path, batch: &[RefUpdateRequest]) -> Result<(), CommandError> {
    let mut stdin_bytes = Vec::with_capacity(batch.len() * 128);
    for req in batch {
        req.op.write_stdin_z(&mut stdin_bytes);
    }
    git_with_stdin(repo_dir, &["update-ref", "--stdin", "-z"], &stdin_bytes).map(|_| ())
}

/// Returns the process-wide single-writer coordinator for `canon`'s repository,
/// keyed by `resolve_git_common_dir(canon)`.
pub(crate) fn repo_writer_coordinator(canon: &Path) -> Arc<RepoWriterCoordinator> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<RepoWriterCoordinator>>>> =
        OnceLock::new();
    let registry = REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    let key = resolve_git_common_dir(canon).unwrap_or_else(|_| canon.to_path_buf());
    let repo_lock = repo_mutation_lock(canon);
    let mut map = registry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if map.len() >= MAX_COORDINATOR_ENTRIES {
        map.retain(|_, arc| Arc::strong_count(arc) > 1);
    }
    map.entry(key.clone())
        .or_insert_with(|| Arc::new(RepoWriterCoordinator::new(key, repo_lock)))
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_cli::{git_text, validate_repo};
    use crate::engine::git_writer::{GitWriter, IndexAction};
    use std::sync::Barrier;

    fn init_temp_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        crate::test_support::git_in(dir.path(), &["init", "-q", "-b", "main"]);
        git_text(dir.path(), &["config", "user.email", "test@example.com"]).expect("config email");
        git_text(dir.path(), &["config", "user.name", "Test User"]).expect("config name");
        git_text(dir.path(), &["config", "commit.gpgsign", "false"]).expect("config gpgsign");
        std::fs::write(dir.path().join("README.md"), "hello\n").expect("write readme");
        git_text(dir.path(), &["add", "README.md"]).expect("git add");
        git_text(dir.path(), &["commit", "-q", "-m", "initial"]).expect("git commit");
        dir
    }

    fn head_oid(repo: &Path) -> String {
        git_text(repo, &["rev-parse", "HEAD"])
            .expect("rev-parse HEAD")
            .trim()
            .to_string()
    }

    fn make_commit(repo: &Path, filename: &str, content: &str) -> String {
        std::fs::write(repo.join(filename), content).expect("write file");
        git_text(repo, &["add", filename]).expect("git add");
        git_text(repo, &["commit", "-q", "-m", &format!("add {filename}")]).expect("git commit");
        head_oid(repo)
    }

    #[test]
    fn batch_isolation_commits_valid_siblings_and_reports_stale_cas_conflict() {
        let dir = init_temp_repo();
        let repo = validate_repo(dir.path().to_str().unwrap()).expect("validate_repo");
        let base_oid = head_oid(&repo);
        let new_oid = make_commit(&repo, "a.txt", "v2\n");
        let stale_oid = "0".repeat(base_oid.len());

        // Pre-create the ref that will receive a stale old-OID CAS update.
        git_text(&repo, &["update-ref", "refs/heads/stale-branch", &new_oid])
            .expect("seed stale-branch");

        let coordinator = repo_writer_coordinator(&repo);
        let ops = vec![
            RefUpdateOp::Create {
                refname: "refs/heads/sibling-1".to_string(),
                new_oid: new_oid.clone(),
            },
            RefUpdateOp::Update {
                refname: "refs/heads/stale-branch".to_string(),
                new_oid: base_oid.clone(),
                old_oid: Some(stale_oid),
            },
            RefUpdateOp::Create {
                refname: "refs/heads/sibling-2".to_string(),
                new_oid: new_oid.clone(),
            },
            RefUpdateOp::Create {
                refname: "refs/heads/sibling-3".to_string(),
                new_oid: base_oid.clone(),
            },
        ];

        let results = coordinator.submit_ref_batch(&repo, ops);
        assert_eq!(results.len(), 4);
        assert!(
            results[0].is_ok(),
            "sibling-1 should commit: {:?}",
            results[0]
        );
        assert!(results[1].is_err(), "stale-branch must fail CAS check");
        let err_msg = results[1].as_ref().unwrap_err().message().to_lowercase();
        assert!(
            err_msg.contains("stale-branch")
                || err_msg.contains("cannot lock ref")
                || err_msg.contains("expected"),
            "stale caller should receive clear conflict error, got: {err_msg}"
        );
        assert!(
            results[2].is_ok(),
            "sibling-2 should commit: {:?}",
            results[2]
        );
        assert!(
            results[3].is_ok(),
            "sibling-3 should commit: {:?}",
            results[3]
        );

        // Verify refs on disk match exact expected OIDs.
        assert_eq!(
            git_text(&repo, &["rev-parse", "refs/heads/sibling-1"])
                .unwrap()
                .trim(),
            new_oid
        );
        assert_eq!(
            git_text(&repo, &["rev-parse", "refs/heads/sibling-2"])
                .unwrap()
                .trim(),
            new_oid
        );
        assert_eq!(
            git_text(&repo, &["rev-parse", "refs/heads/sibling-3"])
                .unwrap()
                .trim(),
            base_oid
        );
        assert_eq!(
            git_text(&repo, &["rev-parse", "refs/heads/stale-branch"])
                .unwrap()
                .trim(),
            new_oid
        );
    }

    #[test]
    fn stress_50_concurrent_ref_updates_and_worktree_index_writes_with_slow_fetch() {
        let dir = init_temp_repo();
        let repo = validate_repo(dir.path().to_str().unwrap()).expect("validate_repo");
        let tip = head_oid(&repo);

        // Create a local bare remote to fetch from.
        let remote_dir = tempfile::tempdir().expect("remote tempdir");
        crate::test_support::git_in(remote_dir.path(), &["init", "--bare", "-q"]);
        git_text(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                remote_dir.path().to_str().unwrap(),
            ],
        )
        .expect("remote add");
        git_text(&repo, &["push", "-q", "origin", "main"]).expect("initial push");

        // Create 5 linked worktrees for concurrent worktree-local index writes.
        let wt_parent = tempfile::tempdir().expect("wt parent");
        let mut worktrees = Vec::new();
        for i in 0..5 {
            let wt_path = wt_parent.path().join(format!("wt-{i}"));
            let branch = format!("wt-branch-{i}");
            crate::engine::worktree::add_worktree(
                repo.to_str().unwrap(),
                wt_path.to_str().unwrap(),
                Some(&branch),
                Some("HEAD"),
                false,
            )
            .expect("add_worktree");
            let wt_canon = validate_repo(wt_path.to_str().unwrap()).expect("validate wt");
            worktrees.push(wt_canon);
        }

        // 50 concurrent ref updates + 5 concurrent worktree-local index writes + 1 slow fetch thread.
        const REF_UPDATES: usize = 50;
        let total_threads = REF_UPDATES + worktrees.len() + 1;
        let barrier = Arc::new(Barrier::new(total_threads));
        let mut handles = Vec::with_capacity(total_threads);

        // Simulated slow fetch running concurrently without holding exclusive common-dir lock.
        {
            let barrier = Arc::clone(&barrier);
            let repo_str = repo.to_string_lossy().into_owned();
            handles.push(std::thread::spawn(move || -> Result<(), String> {
                barrier.wait();
                // Simulate network transfer latency outside exclusive ref lock, then run fetch.
                std::thread::sleep(Duration::from_millis(120));
                GitWriter::fetch(&repo_str, Some("origin"))
                    .map(|_| ())
                    .map_err(|e| format!("fetch failed: {}", e.message()))
            }));
        }

        // 50 concurrent ref updates routed through single-writer queue.
        for i in 0..REF_UPDATES {
            let barrier = Arc::clone(&barrier);
            let repo_clone = repo.clone();
            let tip_clone = tip.clone();
            handles.push(std::thread::spawn(move || -> Result<(), String> {
                barrier.wait();
                let coordinator = repo_writer_coordinator(&repo_clone);
                coordinator
                    .submit_ref_update(
                        &repo_clone,
                        RefUpdateOp::Create {
                            refname: format!("refs/heads/agent-branch-{i:02}"),
                            new_oid: tip_clone,
                        },
                    )
                    .map_err(|e| format!("ref update {i} failed: {}", e.message()))
            }));
        }

        // 5 concurrent worktree-local index writes (per-worktree guard).
        for (i, wt) in worktrees.into_iter().enumerate() {
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || -> Result<(), String> {
                let file_name = format!("worktree-file-{i}.txt");
                std::fs::write(wt.join(&file_name), format!("data-{i}\n"))
                    .map_err(|e| format!("write failed: {e}"))?;
                barrier.wait();
                GitWriter::change_index_with(
                    wt.to_str().unwrap(),
                    &[file_name],
                    IndexAction::Stage,
                    |_| Ok(()),
                )
                .map(|_| ())
                .map_err(|e| format!("index stage {i} failed: {}", e.message()))
            }));
        }

        for handle in handles {
            let res = handle.join().expect("thread panicked");
            assert!(res.is_ok(), "concurrent operation failed: {res:?}");
        }

        // Verify all 50 branches exist at the expected OID.
        for i in 0..REF_UPDATES {
            let refname = format!("refs/heads/agent-branch-{i:02}");
            let actual = git_text(&repo, &["rev-parse", "--verify", &refname])
                .expect("branch must exist")
                .trim()
                .to_string();
            assert_eq!(actual, tip);
        }
    }
}
